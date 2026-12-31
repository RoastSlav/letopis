//! The `mentions` table: the record of items talked about or repeated.
//! Bookkeeping like the review state — never in the change log, never undone.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::ports::{MentionRepo, MentionStat};

use crate::error::db;
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

#[async_trait]
impl MentionRepo for PgStore {
    /// Records one mention of `item` from `capture`, at `at`. An unknown item is
    /// `NotFound` — the check comes before the foreign key, like `mark_nudged`, so both
    /// stores answer the same.
    async fn add_mention(
        &self,
        item: ItemId,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = $1)")
            .bind(item.0)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        if !exists {
            return Err(StoreError::NotFound(format!("item {item}")));
        }
        sqlx::query("INSERT INTO mentions (item_id, capture_id, at) VALUES ($1, $2, $3)")
            .bind(item.0)
            .bind(capture.map(|capture| capture.0))
            .bind(to_db(at))
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The mention stats of the items that have any, one row per item, in the order
    /// asked; items without a mention do not come back.
    async fn mention_stats(&self, items: &[ItemId]) -> Result<Vec<MentionStat>, StoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<uuid::Uuid> = items.iter().map(|item| item.0).collect();
        let rows = sqlx::query_as::<_, (uuid::Uuid, i64, chrono::DateTime<chrono::Utc>)>(
            "SELECT item_id, COUNT(*) AS count, MAX(at) AS latest
             FROM mentions
             WHERE item_id = ANY($1)
             GROUP BY item_id",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut stats = Vec::with_capacity(rows.len());
        for (item, count, latest) in rows {
            stats.push(MentionStat {
                item: ItemId(item),
                count: u32::try_from(count).unwrap_or(u32::MAX),
                latest: from_db(latest)?,
            });
        }
        // The order asked, for a stable answer across stores.
        stats.sort_by(|a, b| {
            items
                .iter()
                .position(|item| *item == a.item)
                .cmp(&items.iter().position(|item| *item == b.item))
        });
        Ok(stats)
    }
}
