//! The small `kv` state: JSON values by key. Bookkeeping that is not knowledge —
//! the dream run's watermark and night reports — lives here, never in the change log.

use async_trait::async_trait;
use letopis_core::{error::StoreError, ports::KvStore};

use crate::error::db;
use crate::pool::PgStore;

#[async_trait]
impl KvStore for PgStore {
    /// The value under `key`, `None` when there is none.
    async fn kv_get(&self, key: &str) -> Result<Option<serde_json::Value>, StoreError> {
        sqlx::query_scalar::<_, serde_json::Value>("SELECT value FROM kv WHERE key = $1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)
    }

    /// The values of the `keys` that exist, in any order — one query over the key array.
    async fn kv_get_many(
        &self,
        keys: &[String],
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, (String, serde_json::Value)>(
            "SELECT key, value FROM kv WHERE key = ANY($1)",
        )
        .bind(keys)
        .fetch_all(&self.pool)
        .await
        .map_err(db)
    }

    /// Stores `value` under `key`, replacing any value already there.
    async fn kv_set(&self, key: &str, value: &serde_json::Value) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO kv (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Removes `key`; a key that is not there is not an error.
    async fn kv_delete(&self, key: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM kv WHERE key = $1")
            .bind(key)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Every key that starts with `prefix`, sorted. `left` compares the prefix exactly —
    /// no `LIKE`, so `_` or `%` in a key are literal, not wildcards.
    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT key FROM kv WHERE left(key, char_length($1)) = $1 ORDER BY key",
        )
        .bind(prefix)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(keys)
    }
}

/// The value under `key`, read inside a transaction: the user marker's
/// before-image, and the undo row's before-image, both read where they are written.
pub(crate) async fn get_tx(
    conn: &mut sqlx::PgConnection,
    key: &str,
) -> Result<Option<serde_json::Value>, StoreError> {
    sqlx::query_scalar::<_, serde_json::Value>("SELECT value FROM kv WHERE key = $1")
        .bind(key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)
}

/// Stores `value` under `key`, replacing any value there, inside a transaction:
/// the `SetOwner` change op writes the marker where it applies it.
pub(crate) async fn set_tx(
    conn: &mut sqlx::PgConnection,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO kv (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// Deletes `key` inside a transaction: undoing the `SetOwner` that made
/// the first marker clears it.
pub(crate) async fn delete_tx(conn: &mut sqlx::PgConnection, key: &str) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM kv WHERE key = $1")
        .bind(key)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The kv round trip: set, get, replace, delete; keys by prefix, sorted.
    #[tokio::test]
    async fn kv_round_trips_and_lists_by_prefix() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        assert_eq!(store.kv_get("dream:last_run").await.unwrap(), None);
        store
            .kv_set("dream:last_run", &json!("2026-12-09T02:00:00Z"))
            .await
            .unwrap();
        assert_eq!(
            store.kv_get("dream:last_run").await.unwrap(),
            Some(json!("2026-12-09T02:00:00Z"))
        );
        // Replacing is an update, not a duplicate.
        store
            .kv_set("dream:last_run", &json!("2026-12-10T02:00:00Z"))
            .await
            .unwrap();
        assert_eq!(
            store.kv_get("dream:last_run").await.unwrap(),
            Some(json!("2026-12-10T02:00:00Z"))
        );
        store
            .kv_set("dream:report:2026-12-09", &json!({"quiet": true}))
            .await
            .unwrap();
        store
            .kv_set("dream:report:2026-12-08", &json!({"quiet": false}))
            .await
            .unwrap();
        let keys = store.kv_keys("dream:report:").await.unwrap();
        assert_eq!(keys, ["dream:report:2026-12-08", "dream:report:2026-12-09"]);
        store.kv_delete("dream:report:2026-12-08").await.unwrap();
        // Deleting a key that is not there is fine.
        store.kv_delete("no/such/key").await.unwrap();
        assert_eq!(store.kv_keys("dream:").await.unwrap().len(), 2);
    }
}
