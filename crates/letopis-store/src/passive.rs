//! Passive records: the batch upsert, the word search over the generated
//! `passive_records.search` column, the counts and the user's forget.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    error::StoreError,
    item::Sensitivity,
    passive::{
        NewPassiveRecord, PassiveKind, PassiveQuery, PassiveRecord, PassiveStats, UpsertCounts,
        query_words,
    },
    ports::PassiveRepo,
};
use uuid::Uuid;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::sql::push_limit;
use crate::time::{from_db, to_db};

/// One `passive_records` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct PassiveRow {
    id: Uuid,
    client: String,
    kind: String,
    key: String,
    title: String,
    location: String,
    text: String,
    at: chrono::DateTime<chrono::Utc>,
    sensitivity: String,
    meta: serde_json::Value,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl PassiveRow {
    /// The domain type.
    fn into_record(self) -> Result<PassiveRecord, StoreError> {
        Ok(PassiveRecord {
            id: self.id,
            client: self.client,
            kind: PassiveKind::from_wire(&self.kind)
                .ok_or_else(|| backend(format!("unknown passive kind {:?}", self.kind)))?,
            key: self.key,
            title: self.title,
            location: self.location,
            text: self.text,
            at: from_db(self.at)?,
            sensitivity: if self.sensitivity == "normal" {
                Sensitivity::Normal
            } else {
                Sensitivity::Sensitive
            },
            meta: self.meta,
            created_at: from_db(self.created_at)?,
            updated_at: from_db(self.updated_at)?,
        })
    }
}

/// Every column the reads return, in the order [`PassiveRow`] reads them.
const ROW_COLUMNS: &str =
    "id, client, kind, key, title, location, text, at, sensitivity, meta, created_at, updated_at";

#[async_trait]
impl PassiveRepo for PgStore {
    /// One transaction, one statement per record: `INSERT … ON CONFLICT … DO UPDATE … WHERE
    /// the content differs … RETURNING (xmax = 0)` tells inserted from updated; a row not
    /// returned is unchanged.
    async fn upsert_passive(
        &self,
        client: &str,
        records: &[NewPassiveRecord],
        at: Timestamp,
    ) -> Result<UpsertCounts, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let mut counts = UpsertCounts::default();
        for record in records {
            let was_insert: Option<bool> = sqlx::query_scalar(
                "INSERT INTO passive_records
                    (id, client, kind, key, title, location, text, at, sensitivity, meta, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'sensitive', $9, $10, $10)
                 ON CONFLICT (client, kind, key) DO UPDATE SET
                    title = EXCLUDED.title,
                    location = EXCLUDED.location,
                    text = EXCLUDED.text,
                    at = EXCLUDED.at,
                    meta = EXCLUDED.meta,
                    updated_at = EXCLUDED.updated_at
                 WHERE (passive_records.title, passive_records.location, passive_records.text,
                        passive_records.at, passive_records.meta) IS DISTINCT FROM
                       (EXCLUDED.title, EXCLUDED.location, EXCLUDED.text, EXCLUDED.at, EXCLUDED.meta)
                 RETURNING (xmax = 0)",
            )
            .bind(Uuid::now_v7())
            .bind(client)
            .bind(record.kind.as_wire())
            .bind(&record.key)
            .bind(&record.title)
            .bind(&record.location)
            .bind(&record.text)
            .bind(to_db(record.at))
            .bind(&record.meta)
            .bind(to_db(at))
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
            match was_insert {
                Some(true) => counts.inserted += 1,
                Some(false) => counts.updated += 1,
                None => counts.unchanged += 1,
            }
        }
        tx.commit().await.map_err(db)?;
        Ok(counts)
    }

    /// Records matching any word of the query — the title and the text, never the
    /// location/URL — more matched words first, ties newest `at` first. The word filter
    /// runs through the generated `search` column (GIN); the match counts are plain
    /// lowercased substring checks, the same rule the memory store applies.
    async fn search_passive(&self, query: &PassiveQuery) -> Result<Vec<PassiveRecord>, StoreError> {
        let words = query_words(&query.words);
        let mut qb = sqlx::QueryBuilder::new(format!(
            "SELECT {ROW_COLUMNS} FROM passive_records WHERE TRUE"
        ));
        if !words.is_empty() {
            let tsquery = words.join(" | ");
            qb.push(" AND search @@ to_tsquery('simple', ")
                .push_bind(tsquery.as_str())
                .push(")");
        }
        if let Some(kind) = query.kind {
            qb.push(" AND kind = ").push_bind(kind.as_wire());
        }
        if let Some(since) = query.since {
            qb.push(" AND at >= ").push_bind(to_db(since));
        }
        if let Some(until) = query.until {
            qb.push(" AND at <= ").push_bind(to_db(until));
        }
        if words.is_empty() {
            qb.push(" ORDER BY at DESC, id");
        } else {
            qb.push(" ORDER BY (");
            for (n, word) in words.iter().enumerate() {
                if n > 0 {
                    qb.push(" + ");
                }
                qb.push("CASE WHEN position(")
                    .push_bind(word.as_str())
                    .push(" IN lower(title || ' ' || text)) > 0 THEN 1 ELSE 0 END");
            }
            qb.push(") DESC, at DESC, id");
        }
        push_limit(&mut qb, query.limit);
        qb.build_query_as::<PassiveRow>()
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .into_iter()
            .map(PassiveRow::into_record)
            .collect()
    }

    /// How many records of `client`, narrowed by kind and by an exact location.
    async fn count_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        let mut qb =
            sqlx::QueryBuilder::new("SELECT count(*) FROM passive_records WHERE client = ");
        qb.push_bind(client);
        if let Some(kind) = kind {
            qb.push(" AND kind = ").push_bind(kind.as_wire());
        }
        if let Some(location) = location {
            qb.push(" AND location = ").push_bind(location);
        }
        let count: i64 = qb
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(count.max(0) as u64)
    }

    /// Forgets the records of `client` matching the kind and exact location; how many went.
    async fn delete_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        let mut qb = sqlx::QueryBuilder::new("DELETE FROM passive_records WHERE client = ");
        qb.push_bind(client);
        if let Some(kind) = kind {
            qb.push(" AND kind = ").push_bind(kind.as_wire());
        }
        if let Some(location) = location {
            qb.push(" AND location = ").push_bind(location);
        }
        let gone = qb.build().execute(&self.pool).await.map_err(db)?;
        Ok(gone.rows_affected())
    }

    /// Forgets exactly the records of `client` whose `(kind, key)` is named — three
    /// binds in one statement inside one transaction, so any number of keys stays
    /// within Postgres' parameter limit; unknown keys and other clients' rows are left
    /// alone.
    async fn delete_passive_keys(
        &self,
        client: &str,
        keys: &[(PassiveKind, String)],
    ) -> Result<u64, StoreError> {
        if keys.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        let kinds: Vec<&str> = keys.iter().map(|(kind, _)| kind.as_wire()).collect();
        let names: Vec<&str> = keys.iter().map(|(_, key)| key.as_str()).collect();
        let gone = sqlx::query(
            "DELETE FROM passive_records WHERE client = $1 AND (kind, key) IN (SELECT * FROM UNNEST($2::text[], $3::text[]))",
        )
        .bind(client)
        .bind(&kinds)
        .bind(&names)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        tx.commit().await.map_err(db)?;
        Ok(gone)
    }

    /// The total count and the client of the newest `updated_at` (ties: the alphabetically
    /// first client, so every call reads the same).
    async fn passive_stats(&self) -> Result<PassiveStats, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM passive_records")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        let last: Option<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT client, updated_at FROM passive_records
             ORDER BY updated_at DESC, client ASC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        Ok(PassiveStats {
            count: count.max(0) as u64,
            last: last
                .map(|(client, at)| from_db(at).map(|at| (client, at)))
                .transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table's own CHECK refuses a kind outside the collector's record types, even with
    /// the code check bypassed. Skipped without LETOPIS_TEST_DATABASE_URL, like the other
    /// store tests.
    #[tokio::test]
    async fn the_table_check_refuses_a_bad_kind() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let bad = sqlx::query(
            "INSERT INTO passive_records (id, client, kind, key, at, created_at, updated_at)
             VALUES ($1, 'desktop', 'bookmark', 'k', now(), now(), now())",
        )
        .bind(Uuid::now_v7())
        .execute(&store.pool)
        .await;
        assert!(bad.is_err());
        let good = sqlx::query(
            "INSERT INTO passive_records (id, client, kind, key, at, created_at, updated_at)
             VALUES ($1, 'desktop', 'visit', 'k', now(), now(), now())",
        )
        .bind(Uuid::now_v7())
        .execute(&store.pool)
        .await;
        assert!(good.is_ok());
    }
}
