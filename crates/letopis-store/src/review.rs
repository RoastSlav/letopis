//! Review state per item. Bookkeeping, not knowledge: never in the change
//! log, not undone by `undo`.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{error::StoreError, ids::ItemId, ports::ReviewRepo, review::ReviewState};
use std::collections::HashMap;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// An `item_review` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ReviewRow {
    item_id: uuid::Uuid,
    shown: i32,
    skips: i32,
    last_shown: Option<chrono::DateTime<chrono::Utc>>,
    snoozed_until: Option<chrono::DateTime<chrono::Utc>>,
    background: bool,
    nudged_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ReviewRow {
    /// The domain type.
    fn into_state(self) -> Result<ReviewState, StoreError> {
        Ok(ReviewState {
            item: ItemId(self.item_id),
            shown: u32::try_from(self.shown)
                .map_err(|_| backend(format!("shown count {} does not fit", self.shown)))?,
            skips: u32::try_from(self.skips)
                .map_err(|_| backend(format!("skip count {} does not fit", self.skips)))?,
            last_shown: self.last_shown.map(from_db).transpose()?,
            snoozed_until: self.snoozed_until.map(from_db).transpose()?,
            background: self.background,
            nudged_at: self.nudged_at.map(from_db).transpose()?,
        })
    }
}

/// The ids as `uuid`s, sorted and without repeats: Postgres refuses to affect
/// the same row twice in one upsert, and the sorted order keeps the foreign-key
/// locks the upsert takes in the one order every writer takes them in — two writers over overlapping sets in different caller orders would
/// otherwise hold rows in different orders and deadlock.
fn dedup(items: &[ItemId]) -> Vec<uuid::Uuid> {
    let mut out: Vec<uuid::Uuid> = items.iter().map(|id| id.0).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[async_trait]
impl ReviewRepo for PgStore {
    /// The state of each item, in the order asked; items with no row yet get the default.
    async fn review_states(&self, items: &[ItemId]) -> Result<Vec<ReviewState>, StoreError> {
        let ids = dedup(items);
        let rows = sqlx::query_as::<_, ReviewRow>(
            "SELECT item_id, shown, skips, last_shown, snoozed_until, background, nudged_at
             FROM item_review WHERE item_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut found: HashMap<uuid::Uuid, ReviewState> = HashMap::with_capacity(rows.len());
        for row in rows {
            found.insert(row.item_id, row.into_state()?);
        }
        Ok(items
            .iter()
            .map(|id| {
                found
                    .get(&id.0)
                    .copied()
                    .unwrap_or_else(|| ReviewState::new(*id))
            })
            .collect())
    }

    /// Counts one more showing for each item and stamps `last_shown` with `at`.
    async fn mark_shown(&self, items: &[ItemId], at: Timestamp) -> Result<(), StoreError> {
        let ids = dedup(items);
        sqlx::query(
            "INSERT INTO item_review (item_id, shown, last_shown, updated_at)
             SELECT i, 1, $2, $2 FROM unnest($1::uuid[]) AS i
             ON CONFLICT (item_id) DO UPDATE SET
                 shown = item_review.shown + 1,
                 last_shown = EXCLUDED.last_shown,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(&ids)
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Counts one more skip and returns the new count.
    async fn mark_skipped(&self, item: ItemId, at: Timestamp) -> Result<u32, StoreError> {
        let row: Option<(i32,)> = sqlx::query_as(
            "WITH bumped AS (
                 INSERT INTO item_review (item_id, skips, updated_at)
                 VALUES ($1, 1, $2)
                 ON CONFLICT (item_id) DO UPDATE SET
                     skips = item_review.skips + 1,
                     updated_at = EXCLUDED.updated_at
                 RETURNING skips
             )
             SELECT skips FROM bumped",
        )
        .bind(item.0)
        .bind(to_db(at))
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        let (skips,) = row.ok_or_else(|| StoreError::NotFound(format!("item {item}")))?;
        u32::try_from(skips).map_err(|_| backend(format!("skip count {skips} does not fit")))
    }

    /// Forgets the skip count (the item was answered, or its rhythm otherwise changed).
    async fn reset_skips(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO item_review (item_id, skips, updated_at)
             VALUES ($1, 0, $2)
             ON CONFLICT (item_id) DO UPDATE SET
                 skips = 0,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(item.0)
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Hides the item from reviews until `until`; afterwards its rhythm resumes.
    /// `updated_at` is the write's own time `at`, never the future `until`.
    async fn snooze(
        &self,
        item: ItemId,
        until: Timestamp,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO item_review (item_id, snoozed_until, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (item_id) DO UPDATE SET
                 snoozed_until = EXCLUDED.snoozed_until,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(item.0)
        .bind(to_db(until))
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Sets or clears the background flag: "Not now" on an old item means "lower its priority
    /// for good".
    async fn set_background(
        &self,
        item: ItemId,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO item_review (item_id, background, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (item_id) DO UPDATE SET
                 background = EXCLUDED.background,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(item.0)
        .bind(on)
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Stamps `nudged_at` with `at`: the item was mentioned once in a receipt.
    /// An unknown item is [`StoreError::NotFound`], as the memory store returns:
    /// the foreign key would otherwise surface as a backend error.
    async fn mark_nudged(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError> {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = $1)")
            .bind(item.0)
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        if !exists {
            return Err(StoreError::NotFound(format!("item {item}")));
        }
        sqlx::query(
            "INSERT INTO item_review (item_id, nudged_at, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (item_id) DO UPDATE SET
                 nudged_at = EXCLUDED.nudged_at,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(item.0)
        .bind(to_db(at))
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::ItemKind;

    /// Deleting an item takes its review row with it (ON DELETE CASCADE). The contract
    /// harness only sees the ports, and items are never hard-deleted through them, so this
    /// one test goes to the database directly. The item is inserted without a change set:
    /// the change log would keep a reference and block the delete.
    #[tokio::test]
    async fn deleting_an_item_removes_its_review_row() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let id = ItemId::new();
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        sqlx::query(
            "INSERT INTO items (id, kind, title, status, provenance, origin, created_at, updated_at)
             VALUES ($1, $2, 'Call the dentist', 'open', 'stated', 'said', $3, $3)",
        )
        .bind(id.0)
        .bind(ItemKind::Task.as_str())
        .bind(to_db(at))
        .execute(&store.pool)
        .await
        .unwrap();
        store.mark_skipped(id, at).await.unwrap();

        sqlx::query("DELETE FROM items WHERE id = $1")
            .bind(id.0)
            .execute(&store.pool)
            .await
            .unwrap();
        let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM item_review")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "the review row went with the item");
    }

    /// `snooze` stamps `updated_at` with the write's own time `at`, never
    /// with the future `until`. The review state carries no `updated_at`, so this goes to
    /// the database directly, like the test above.
    #[tokio::test]
    async fn snooze_stamps_updated_at_with_the_write_time() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let id = ItemId::new();
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let until = "2026-12-15T09:00:00Z".parse().unwrap();
        sqlx::query(
            "INSERT INTO items (id, kind, title, status, provenance, origin, created_at, updated_at)
             VALUES ($1, $2, 'Learn guitar', 'open', 'stated', 'said', $3, $3)",
        )
        .bind(id.0)
        .bind(ItemKind::Intention.as_str())
        .bind(to_db(at))
        .execute(&store.pool)
        .await
        .unwrap();
        store.snooze(id, until, at).await.unwrap();
        let row: (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT updated_at, snoozed_until FROM item_review WHERE item_id = $1")
                .bind(id.0)
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(
            from_db(row.0).unwrap(),
            at,
            "updated_at is the write's time, not the future snooze"
        );
        assert_eq!(
            from_db(row.1).unwrap(),
            until,
            "the snooze itself round-trips"
        );
    }
}
