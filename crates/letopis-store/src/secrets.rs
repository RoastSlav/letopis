//! Sealed secrets (already encrypted; no history).

use async_trait::async_trait;
use letopis_core::{error::StoreError, ports::SecretRepo, settings::SealedSecret};

use crate::error::db;
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `secrets` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct SecretRow {
    name: String,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl SecretRow {
    /// The domain type.
    fn into_secret(self) -> Result<SealedSecret, StoreError> {
        Ok(SealedSecret {
            name: self.name,
            nonce: self.nonce,
            ciphertext: self.ciphertext,
            created_at: from_db(self.created_at)?,
            updated_at: from_db(self.updated_at)?,
        })
    }
}

#[async_trait]
impl SecretRepo for PgStore {
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError> {
        SealedSecret::valid_name(&secret.name)?;
        sqlx::query(
            "INSERT INTO secrets (name, nonce, ciphertext, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (name) DO UPDATE SET nonce = EXCLUDED.nonce,
               ciphertext = EXCLUDED.ciphertext, updated_at = EXCLUDED.updated_at",
        )
        .bind(secret.name.as_str())
        .bind(secret.nonce.as_slice())
        .bind(secret.ciphertext.as_slice())
        .bind(to_db(secret.created_at))
        .bind(to_db(secret.updated_at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        sqlx::query_as::<_, SecretRow>(
            "SELECT name, nonce, ciphertext, created_at, updated_at FROM secrets WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(SecretRow::into_secret)
        .transpose()
    }

    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        sqlx::query_as::<_, SecretRow>(
            "SELECT name, nonce, ciphertext, created_at, updated_at FROM secrets ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(SecretRow::into_secret)
        .collect()
    }

    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM secrets WHERE name = $1")
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table's own CHECK refuses a bad name even with the code check bypassed.
    /// Skipped without LETOPIS_TEST_DATABASE_URL, like the other store tests.
    #[tokio::test]
    async fn the_table_check_refuses_a_bad_name() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let bad = sqlx::query(
            "INSERT INTO secrets (name, nonce, ciphertext, created_at, updated_at)
             VALUES ('Bad-Name', '\\x00', '\\x00', now(), now())",
        )
        .execute(&store.pool)
        .await;
        assert!(bad.is_err());
        let good = sqlx::query(
            "INSERT INTO secrets (name, nonce, ciphertext, created_at, updated_at)
             VALUES ('good_name', '\\x00', '\\x00', now(), now())",
        )
        .execute(&store.pool)
        .await;
        assert!(good.is_ok());
    }
}
