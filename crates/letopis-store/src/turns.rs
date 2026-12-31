//! Conversation turns: the `TurnRepo` implementation for the Postgres store.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    error::{DomainError, StoreError},
    ids::{CaptureId, TurnId},
    ports::TurnRepo,
    turn::{Speaker, Turn},
};

use crate::captures::{sensitivity_from_str, sensitivity_to_str};
use crate::error::db;
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `turns` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct TurnRow {
    id: uuid::Uuid,
    channel: String,
    speaker: String,
    text: String,
    capture_id: Option<uuid::Uuid>,
    sensitivity: String,
    at: chrono::DateTime<chrono::Utc>,
}

impl TurnRow {
    /// The domain type.
    fn into_turn(self) -> Result<Turn, StoreError> {
        Ok(Turn {
            id: TurnId(self.id),
            channel: self.channel,
            speaker: speaker_from_str(&self.speaker)?,
            text: self.text,
            capture: self.capture_id.map(CaptureId),
            sensitivity: sensitivity_from_str(&self.sensitivity)?,
            at: from_db(self.at)?,
        })
    }
}

/// `Speaker` as the database spells it.
fn speaker_to_str(speaker: Speaker) -> &'static str {
    match speaker {
        Speaker::User => "user",
        Speaker::Bayun => "bayun",
        Speaker::Assistant => "assistant",
    }
}

/// `Speaker` from the database.
fn speaker_from_str(s: &str) -> Result<Speaker, StoreError> {
    match s {
        "user" => Ok(Speaker::User),
        "bayun" => Ok(Speaker::Bayun),
        "assistant" => Ok(Speaker::Assistant),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "speaker",
            format!("unknown speaker {other:?}"),
        ))),
    }
}

#[async_trait]
impl TurnRepo for PgStore {
    /// Stores a turn.
    async fn add_turn(&self, turn: &Turn) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO turns (id, channel, speaker, text, capture_id, sensitivity, at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(turn.id.0)
        .bind(turn.channel.as_str())
        .bind(speaker_to_str(turn.speaker))
        .bind(turn.text.as_str())
        .bind(turn.capture.map(|c| c.0))
        .bind(sensitivity_to_str(turn.sensitivity))
        .bind(to_db(turn.at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Stores a turn unless its id exists; `true` when it was new.
    async fn add_turn_once(&self, turn: &Turn) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "INSERT INTO turns (id, channel, speaker, text, capture_id, sensitivity, at)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (id) DO NOTHING",
        )
        .bind(turn.id.0)
        .bind(turn.channel.as_str())
        .bind(speaker_to_str(turn.speaker))
        .bind(turn.text.as_str())
        .bind(turn.capture.map(|c| c.0))
        .bind(sensitivity_to_str(turn.sensitivity))
        .bind(to_db(turn.at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }

    /// Turns in a channel at or after `since`, oldest first, at most `limit` (the newest ones).
    async fn recent_turns(
        &self,
        channel: &str,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let mut rows = sqlx::query_as::<_, TurnRow>(
            "SELECT id, channel, speaker, text, capture_id, sensitivity, at FROM turns
             WHERE channel = $1 AND at >= $2 ORDER BY at DESC, id DESC LIMIT $3",
        )
        .bind(channel)
        .bind(to_db(since))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        // The query gives the newest first; callers want the window oldest first.
        rows.reverse();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_turn()?);
        }
        Ok(out)
    }

    /// The oldest `limit` turns strictly after `after`, oldest first, plus every
    /// further turn with the same `at` as the last of them; `limit` 0 gives
    /// nothing. The upper bound keeps the tie at the cut whole: the subquery
    /// finds the `at` of the `limit`-th turn, and every turn up to it comes.
    async fn turns_after(
        &self,
        channel: &str,
        after: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, TurnRow>(
            "SELECT id, channel, speaker, text, capture_id, sensitivity, at FROM turns
             WHERE channel = $1 AND at > $2
               AND at <= COALESCE(
                   (SELECT at FROM turns WHERE channel = $1 AND at > $2
                    ORDER BY at, id OFFSET $3 - 1 LIMIT 1),
                   'infinity')
             ORDER BY at, id",
        )
        .bind(channel)
        .bind(to_db(after))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_turn()?);
        }
        Ok(out)
    }

    /// Turns in every channel but the excluded ones, at or after `since`, oldest first.
    async fn recent_turns_excluding(
        &self,
        exclude_prefixes: &[&str],
        exclude_exact: &[&str],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let prefixes: Vec<String> = exclude_prefixes.iter().map(|s| (*s).to_string()).collect();
        let exact: Vec<String> = exclude_exact.iter().map(|s| (*s).to_string()).collect();
        let mut rows = sqlx::query_as::<_, TurnRow>(
            "SELECT id, channel, speaker, text, capture_id, sensitivity, at FROM turns
             WHERE at >= $1 AND channel <> ALL($2::text[])
               AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS p WHERE starts_with(channel, p))
             ORDER BY at DESC, id DESC LIMIT $4",
        )
        .bind(to_db(since))
        .bind(&exact)
        .bind(&prefixes)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.reverse();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_turn()?);
        }
        Ok(out)
    }

    /// The newest `limit` turns in a channel strictly before `before`, oldest first.
    async fn turns_before(
        &self,
        channel: &str,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let mut rows = sqlx::query_as::<_, TurnRow>(
            "SELECT id, channel, speaker, text, capture_id, sensitivity, at FROM turns
             WHERE channel = $1 AND at < $2 ORDER BY at DESC, id DESC LIMIT $3",
        )
        .bind(channel)
        .bind(to_db(before))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.reverse();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_turn()?);
        }
        Ok(out)
    }

    /// Raises the capture's `normal` turns to `sensitive`.
    async fn raise_turn_sensitivity(&self, capture: CaptureId) -> Result<u64, StoreError> {
        let result = sqlx::query(
            "UPDATE turns SET sensitivity = 'sensitive'
             WHERE capture_id = $1 AND sensitivity = 'normal'",
        )
        .bind(capture.0)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected())
    }

    /// Raises the listed `normal` turns to `sensitive`.
    async fn raise_turns_sensitivity(&self, ids: &[TurnId]) -> Result<u64, StoreError> {
        let ids: Vec<uuid::Uuid> = ids.iter().map(|id| id.0).collect();
        let result = sqlx::query(
            "UPDATE turns SET sensitivity = 'sensitive'
             WHERE id = ANY($1) AND sensitivity = 'normal'",
        )
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use letopis_core::item::Sensitivity;

    /// Every speaker survives the database codec, the assistant included.
    #[test]
    fn every_speaker_round_trips_through_the_codec() {
        for speaker in [Speaker::User, Speaker::Bayun, Speaker::Assistant] {
            assert_eq!(speaker_from_str(speaker_to_str(speaker)).unwrap(), speaker);
        }
        assert_eq!(speaker_to_str(Speaker::Assistant), "assistant");
    }

    /// Turns at the same time come back in the same order, every call.
    #[tokio::test]
    async fn recent_turns_ties_are_stable() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T09:00:00Z".parse().unwrap();
        let turn = |speaker: Speaker, text: &str| Turn {
            id: TurnId::new(),
            channel: "dm".into(),
            speaker,
            text: text.into(),
            capture: None,
            sensitivity: Default::default(),
            at,
        };
        let a = turn(Speaker::User, "one");
        let b = turn(Speaker::Bayun, "two");
        store.add_turn(&a).await.unwrap();
        store.add_turn(&b).await.unwrap();
        // The window is oldest first, so tied turns keep the smaller id first.
        let mut expected = vec![a.id, b.id];
        expected.sort_unstable();
        for _ in 0..2 {
            let window = store.recent_turns("dm", at, 10).await.unwrap();
            let ids: Vec<_> = window.iter().map(|t| t.id).collect();
            assert_eq!(ids, expected);
        }
    }

    /// A turn inserted the old way, without the column, reads back `Normal` (migration 0027).
    #[tokio::test]
    async fn an_old_style_turn_insert_reads_normal() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at: Timestamp = "2026-12-08T09:00:00Z".parse().unwrap();
        sqlx::query(
            "INSERT INTO turns (id, channel, speaker, text, at) VALUES ($1, 'dm', 'user', 'old', $2)",
        )
        .bind(TurnId::new().0)
        .bind(to_db(at))
        .execute(&store.pool)
        .await
        .unwrap();
        let got = store.recent_turns("dm", at, 5).await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].sensitivity, Sensitivity::Normal);
    }
}
