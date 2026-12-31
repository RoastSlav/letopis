//! The `captures` and `capture_files` tables: [`CaptureRepo`].

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    capture::{
        Capture, CaptureStatus, Enrichment, FileRef, ImageNote, NewCapture, capture_job_key,
        source_turns_key,
    },
    error::StoreError,
    ids::CaptureId,
    job::{CapturePayload, JobKind},
    ports::{CaptureJob, CaptureRepo},
};
use std::collections::HashMap;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::sql::push_limit;
use crate::time::{from_db, to_db, truncate};

/// The columns of a `captures` row, in the order every query reads them.
const CAPTURE_COLUMNS: &str = "id, source, kind, raw_text, said_at, channel, imported_from, \
     sensitivity, transcript, pages, images, documents, status, error, saved_at, processed_at";

/// A `captures` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct CaptureRow {
    id: uuid::Uuid,
    source: String,
    kind: String,
    raw_text: String,
    said_at: chrono::DateTime<chrono::Utc>,
    channel: Option<String>,
    imported_from: Option<String>,
    sensitivity: String,
    transcript: Option<String>,
    pages: serde_json::Value,
    images: serde_json::Value,
    documents: serde_json::Value,
    status: String,
    error: Option<String>,
    saved_at: chrono::DateTime<chrono::Utc>,
    processed_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl CaptureRow {
    /// The domain type, with its files and enrichment.
    fn into_capture(self, files: Vec<FileRef>) -> Result<Capture, StoreError> {
        Ok(Capture {
            id: CaptureId(self.id),
            input: NewCapture {
                source: source_from_str(&self.source)?,
                kind: kind_from_str(&self.kind)?,
                raw_text: self.raw_text,
                files,
                said_at: from_db(self.said_at)?,
                channel: self.channel,
                imported_from: self.imported_from,
                sensitivity: sensitivity_from_str(&self.sensitivity)?,
            },
            enrichment: Enrichment {
                transcript: self.transcript,
                pages: serde_json::from_value(self.pages).map_err(backend)?,
                images: serde_json::from_value(self.images).map_err(backend)?,
                documents: serde_json::from_value(self.documents).map_err(backend)?,
            },
            status: status_from_str(&self.status)?,
            error: self.error,
            saved_at: from_db(self.saved_at)?,
            processed_at: self.processed_at.map(from_db).transpose()?,
        })
    }
}

mod codec;
mod files;
mod imported;

use codec::{
    kind_from_str, kind_to_str, source_from_str, source_to_str, status_from_str, status_to_str,
};
pub(crate) use codec::{sensitivity_from_str, sensitivity_to_str};
use files::files_of_many;

#[async_trait]
impl CaptureRepo for PgStore {
    /// Saves the capture and its files as pending; the files keep their order as positions.
    async fn save_capture(
        &self,
        capture: NewCapture,
        at: Timestamp,
    ) -> Result<Capture, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let id = CaptureId::new();
        insert_capture_tx(&mut tx, &capture, at, id.0).await?;
        tx.commit().await.map_err(db)?;
        saved_capture(capture, at, id)
    }

    /// Saves the capture, its files, the source-turns note and the job in one
    /// transaction: the job goes in **last**, so a job the database refuses
    /// (`max_attempts` 0 breaks its `CHECK`) fails the whole write and the
    /// capture and its note roll back with it.
    async fn save_capture_queued(
        &self,
        capture: NewCapture,
        at: Timestamp,
        job: CaptureJob,
    ) -> Result<Capture, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let id = CaptureId::new();
        insert_capture_tx(&mut tx, &capture, at, id.0).await?;
        if let Some(turns) = &job.source_turns {
            crate::kv::set_tx(&mut tx, &source_turns_key(id), turns).await?;
        }
        let payload = serde_json::to_value(CapturePayload {
            capture: id,
            source: job.source,
        })
        .map_err(backend)?;
        sqlx::query(
            "INSERT INTO jobs (id, kind, payload, run_at, unique_key, max_attempts, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $4)",
        )
        .bind(letopis_core::ids::JobId::new().0)
        .bind(JobKind::process_capture().as_str())
        .bind(&payload)
        .bind(to_db(job.run_at))
        .bind(capture_job_key(id))
        .bind(
            i32::try_from(job.max_attempts)
                .map_err(|_| backend("max_attempts does not fit the database"))?,
        )
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        saved_capture(capture, at, id)
    }

    /// One capture with its files, `None` when there is none.
    async fn capture(&self, id: CaptureId) -> Result<Option<Capture>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures WHERE id = $1"
        ));
        let row = sqlx::query_as::<_, CaptureRow>(sql)
            .bind(id.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        match row {
            Some(row) => {
                let mut files = files_of_many(&self.pool, &[id.0]).await?;
                row.into_capture(files.remove(&id.0).unwrap_or_default())
                    .map(Some)
            }
            None => Ok(None),
        }
    }

    /// Many captures in one query, in the order asked, skipping unknown ids.
    /// Postgres does not promise an order for `= ANY`, so the rows are
    /// re-sorted in Rust to the order asked — the same convention as
    /// [`MentionRepo::mention_stats`](letopis_core::ports::MentionRepo::mention_stats).
    async fn captures_by_ids(&self, ids: &[CaptureId]) -> Result<Vec<Capture>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: Vec<uuid::Uuid> = ids.iter().map(|id| id.0).collect();
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures WHERE id = ANY($1)"
        ));
        let rows = sqlx::query_as::<_, CaptureRow>(sql)
            .bind(&wanted)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut files = files_of_many(&self.pool, &wanted).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.id;
            out.push(row.into_capture(files.remove(&id).unwrap_or_default())?);
        }
        // The order asked, for a stable answer across stores: the first index of
        // each id (what `position` returns), so a repeated id keeps its first place
        // — one map lookup per comparison, not two scans.
        let positions: HashMap<uuid::Uuid, usize> =
            ids.iter()
                .enumerate()
                .fold(HashMap::new(), |mut map, (index, id)| {
                    map.entry(id.0).or_insert(index);
                    map
                });
        out.sort_by(|a, b| positions[&a.id.0].cmp(&positions[&b.id.0]));
        Ok(out)
    }

    /// Stores what enrichment found, replacing earlier enrichment; status, error and
    /// `processed_at` stay as they are.
    async fn set_enrichment(&self, id: CaptureId, e: &Enrichment) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE captures
             SET transcript = $1, pages = $2, images = $3, documents = $4
             WHERE id = $5",
        )
        .bind(e.transcript.as_deref())
        .bind(serde_json::to_value(&e.pages).map_err(backend)?)
        .bind(serde_json::to_value(&e.images).map_err(backend)?)
        .bind(serde_json::to_value(&e.documents).map_err(backend)?)
        .bind(id.0)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        require_row(result.rows_affected(), id)
    }

    /// Appends the note to the enrichment's images, replacing one with the same
    /// `sha256`; status, error and `processed_at` untouched. One `UPDATE` with
    /// jsonb: the same-sha256 entries are filtered out in order, then the note is
    /// appended — `jsonb_agg` of no rows is NULL, which would break the NOT NULL
    /// column, so the filtered array falls back to `[]`. No row updated → NotFound.
    async fn add_image_note(&self, id: CaptureId, note: &ImageNote) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE captures
             SET images = COALESCE(
                    (SELECT jsonb_agg(e ORDER BY n)
                     FROM jsonb_array_elements(images) WITH ORDINALITY AS t(e, n)
                     WHERE e->>'sha256' <> $2),
                    '[]'::jsonb) || jsonb_build_array($3)
             WHERE id = $1",
        )
        .bind(id.0)
        .bind(note.sha256.as_str())
        .bind(serde_json::to_value(note).map_err(backend)?)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        require_row(result.rows_affected(), id)
    }

    /// Sets the status, with an error message for `Failed`, and `processed_at`.
    async fn set_capture_status(
        &self,
        id: CaptureId,
        status: CaptureStatus,
        error: Option<String>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE captures SET status = $1, error = $2, processed_at = $3 WHERE id = $4",
        )
        .bind(status_to_str(status))
        .bind(error.as_deref())
        .bind(to_db(at))
        .bind(id.0)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        require_row(result.rows_affected(), id)
    }

    /// Raises a `normal` capture to `sensitive`; `true` when it changed.
    async fn raise_capture_sensitivity(&self, id: CaptureId) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE captures SET sensitivity = 'sensitive'
             WHERE id = $1 AND sensitivity = 'normal'",
        )
        .bind(id.0)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }

    /// Captures said at or after `since`, newest first, at most `limit`.
    async fn recent_captures(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures WHERE said_at >= $1 \
             ORDER BY said_at DESC, id DESC LIMIT $2"
        ));
        let rows = sqlx::query_as::<_, CaptureRow>(sql)
            .bind(to_db(since))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let wanted: Vec<uuid::Uuid> = rows.iter().map(|row| row.id).collect();
        let mut files = files_of_many(&self.pool, &wanted).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.id;
            out.push(row.into_capture(files.remove(&id).unwrap_or_default())?);
        }
        Ok(out)
    }

    /// The import's rerun capture read, in [`imported`].
    async fn imported_captures(
        &self,
        prefix: &str,
    ) -> Result<Vec<(CaptureId, String)>, StoreError> {
        imported::imported_captures(&self.pool, prefix).await
    }

    /// Captures saved at or after `since` (by `saved_at`), newest first, at most
    /// `limit`.
    async fn captures_saved_since(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures WHERE saved_at >= $1 \
             ORDER BY saved_at DESC, id DESC LIMIT $2"
        ));
        let rows = sqlx::query_as::<_, CaptureRow>(sql)
            .bind(to_db(since))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let wanted: Vec<uuid::Uuid> = rows.iter().map(|row| row.id).collect();
        let mut files = files_of_many(&self.pool, &wanted).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.id;
            out.push(row.into_capture(files.remove(&id).unwrap_or_default())?);
        }
        Ok(out)
    }

    /// The captures never processed: pending, not imported, and no job
    /// ever seen with their key — [`UNPROCESSED_WHERE`] covers every state, queued,
    /// done or given up, so a capture whose job gave up is not left behind.
    /// Oldest first; `limit` bounds the list, 0 means no limit
    /// ([`push_limit`](crate::sql::push_limit)).
    async fn unprocessed_captures(&self, limit: u32) -> Result<Vec<Capture>, StoreError> {
        let mut qb = sqlx::QueryBuilder::new(format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures
             WHERE {UNPROCESSED_WHERE}
             ORDER BY said_at ASC, id ASC"
        ));
        push_limit(&mut qb, limit);
        let rows = qb
            .build_query_as::<CaptureRow>()
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let wanted: Vec<uuid::Uuid> = rows.iter().map(|row| row.id).collect();
        let mut files = files_of_many(&self.pool, &wanted).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.id;
            out.push(row.into_capture(files.remove(&id).unwrap_or_default())?);
        }
        Ok(out)
    }

    /// The captures never processed, counted: [`UNPROCESSED_WHERE`], the one
    /// rule [`unprocessed_captures`](Self::unprocessed_captures) shares.
    async fn count_unprocessed_captures(&self) -> Result<u32, StoreError> {
        let sql = format!("SELECT COUNT(*) FROM captures WHERE {UNPROCESSED_WHERE}");
        // UNPROCESSED_WHERE is a constant; no input reaches the string.
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        capture_count_u32(count)
    }

    /// How many captures were said at or after `since` (by `said_at`, inclusive): the
    /// one rule [`recent_captures`](Self::recent_captures) filters by, counted.
    async fn count_captures_since(&self, since: Timestamp) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM captures WHERE said_at >= $1")
            .bind(to_db(since))
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        capture_count_u32(count)
    }
}

/// The "never processed" rule, one string both the list and the count use so
/// they cannot drift: pending, not imported, and no job ever seen with their key — the
/// `NOT EXISTS` covers every state, queued, done or given up, so a capture whose job
/// gave up is not left behind.
const UNPROCESSED_WHERE: &str = "status = 'pending'
   AND source <> 'import'
   AND NOT EXISTS (
       SELECT 1 FROM jobs WHERE unique_key = 'capture:' || captures.id::text
   )";

/// A database count as `u32`; one that does not fit is a backend error.
fn capture_count_u32(count: i64) -> Result<u32, StoreError> {
    u32::try_from(count).map_err(|_| backend(format!("capture count {count} does not fit")))
}

/// An update that touched no row is a missing record.
fn require_row(rows_affected: u64, id: CaptureId) -> Result<(), StoreError> {
    if rows_affected == 0 {
        return Err(StoreError::NotFound(format!("capture {id}")));
    }
    Ok(())
}

/// Writes the capture row and its files on `tx`'s connection inside its open
/// transaction, in position order; the caller commits. Shared by
/// [`CaptureRepo::save_capture`] and [`CaptureRepo::save_capture_queued`].
async fn insert_capture_tx(
    tx: &mut sqlx::PgConnection,
    capture: &NewCapture,
    at: Timestamp,
    id: uuid::Uuid,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO captures
            (id, source, kind, raw_text, said_at, channel, imported_from, sensitivity, saved_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(source_to_str(capture.source))
    .bind(kind_to_str(capture.kind))
    .bind(capture.raw_text.as_str())
    .bind(to_db(capture.said_at))
    .bind(capture.channel.as_deref())
    .bind(capture.imported_from.as_deref())
    .bind(sensitivity_to_str(capture.sensitivity))
    .bind(to_db(at))
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    for (position, file) in capture.files.iter().enumerate() {
        sqlx::query(
            "INSERT INTO capture_files (capture_id, position, sha256, mime, name, bytes, duration_secs)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(
            i32::try_from(position)
                .map_err(|_| backend("a capture cannot have that many files"))?,
        )
        .bind(file.sha256.as_str())
        .bind(file.mime.as_str())
        .bind(file.name.as_deref())
        .bind(
            i64::try_from(file.bytes)
                .map_err(|_| backend(format!("file size {} does not fit", file.bytes)))?,
        )
        .bind(file.duration_secs)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// The [`Capture`] handed back for a just-saved one. The database keeps
/// microseconds; hand back what it will store, so this equals the capture read
/// back.
fn saved_capture(capture: NewCapture, at: Timestamp, id: CaptureId) -> Result<Capture, StoreError> {
    Ok(Capture {
        id,
        input: NewCapture {
            said_at: truncate(capture.said_at)?,
            ..capture
        },
        enrichment: Enrichment::default(),
        status: CaptureStatus::Pending,
        error: None,
        saved_at: truncate(at)?,
        processed_at: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::capture::{CaptureKind, CaptureSource};
    use letopis_core::item::Sensitivity;

    /// A plain text capture said at `said_at`.
    fn capture(said_at: Timestamp) -> NewCapture {
        NewCapture {
            source: CaptureSource::Cli,
            kind: CaptureKind::Text,
            raw_text: "hello".into(),
            files: Vec::new(),
            said_at,
            channel: None,
            imported_from: None,
            sensitivity: Sensitivity::Normal,
        }
    }

    /// A capture saved with sub-microsecond times equals the one read back.
    #[tokio::test]
    async fn save_matches_reload_with_sub_microsecond_times() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let said = "2026-12-08T09:00:00.123456789Z".parse().unwrap();
        let saved_at = "2026-12-08T09:00:01.987654321Z".parse().unwrap();
        let saved = store.save_capture(capture(said), saved_at).await.unwrap();
        // The microseconds are kept; the rest is what Postgres drops.
        assert_eq!(saved.saved_at.as_microsecond(), saved_at.as_microsecond());
        let reloaded = store
            .capture(saved.id)
            .await
            .unwrap()
            .expect("saved capture");
        assert_eq!(saved, reloaded);
    }

    /// Captures said at the same time come back newest id first, every call.
    #[tokio::test]
    async fn recent_captures_ties_keep_the_newest_id_first() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let said = "2026-12-08T09:00:00Z".parse().unwrap();
        let a = store.save_capture(capture(said), said).await.unwrap();
        let b = store.save_capture(capture(said), said).await.unwrap();
        // Newest id first, whatever the ids happen to be.
        let mut expected = vec![a.id, b.id];
        expected.sort_unstable();
        expected.reverse();
        for _ in 0..2 {
            let recent = store.recent_captures(said, 10).await.unwrap();
            let ids: Vec<_> = recent.iter().map(|c| c.id).collect();
            assert_eq!(ids, expected);
        }
    }
}
