//! Web login storage: the credentials row, the TOTP step, the throttle, the
//! recovery codes and the sessions, in PostgreSQL.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    error::StoreError,
    ports::WebAuthRepo,
    web_auth::{WebCredentials, WebSession, WebThrottle},
};

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `web_auth` row as sqlx reads it. `failed` is an INTEGER and sqlx has no `u32` for
/// Postgres, so it arrives as `i32` and converts with `unwrap_or(0)`.
#[derive(sqlx::FromRow)]
struct CredentialsRow {
    password_hash: String,
    last_totp_step: Option<i64>,
    failed: i32,
    locked_until: Option<chrono::DateTime<chrono::Utc>>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl CredentialsRow {
    fn into_credentials(self) -> Result<WebCredentials, StoreError> {
        Ok(WebCredentials {
            password_hash: self.password_hash,
            last_totp_step: self.last_totp_step,
            failed: u32::try_from(self.failed).unwrap_or(0),
            locked_until: self.locked_until.map(from_db).transpose()?,
            updated_at: from_db(self.updated_at)?,
        })
    }
}

/// A `web_sessions` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct SessionRow {
    token_hash: String,
    created_at: chrono::DateTime<chrono::Utc>,
    last_seen_at: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
    stepup_until: Option<chrono::DateTime<chrono::Utc>>,
    show_sensitive: bool,
    csrf_token: String,
}

impl SessionRow {
    fn into_session(self) -> Result<WebSession, StoreError> {
        Ok(WebSession {
            token_hash: self.token_hash,
            created_at: from_db(self.created_at)?,
            last_seen_at: from_db(self.last_seen_at)?,
            expires_at: from_db(self.expires_at)?,
            stepup_until: self.stepup_until.map(from_db).transpose()?,
            show_sensitive: self.show_sensitive,
            csrf_token: self.csrf_token,
        })
    }
}

/// The insert of one session, bound and ready to run on a pool or a transaction.
fn insert_session(
    session: &WebSession,
) -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(
        "INSERT INTO web_sessions (token_hash, created_at, last_seen_at, expires_at,
                                   stepup_until, show_sensitive, csrf_token)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(session.token_hash.as_str())
    .bind(to_db(session.created_at))
    .bind(to_db(session.last_seen_at))
    .bind(to_db(session.expires_at))
    .bind(session.stepup_until.map(to_db))
    .bind(session.show_sensitive)
    .bind(session.csrf_token.as_str())
}

#[async_trait]
impl WebAuthRepo for PgStore {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        sqlx::query_as::<_, CredentialsRow>(
            "SELECT password_hash, last_totp_step, failed, locked_until, updated_at
             FROM web_auth WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(CredentialsRow::into_credentials)
        .transpose()
    }

    /// Init or reset in one transaction: the new hash, a fresh throttle, the new
    /// recovery codes and no sessions.
    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query(
            "INSERT INTO web_auth (id, password_hash, last_totp_step, failed, locked_until, updated_at)
             VALUES (1, $1, NULL, 0, NULL, $2)
             ON CONFLICT (id) DO UPDATE SET password_hash = EXCLUDED.password_hash,
                 last_totp_step = NULL, failed = 0, locked_until = NULL,
                 updated_at = EXCLUDED.updated_at",
        )
        .bind(password_hash)
        .bind(to_db(now))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query("DELETE FROM web_recovery_codes")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("INSERT INTO web_recovery_codes (code_hash) SELECT unnest($1::text[])")
            .bind(recovery_hashes.to_vec())
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("DELETE FROM web_sessions")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// One statement: the row lock makes the compare-and-set atomic, so a concurrent
    /// claim of the same step has exactly one winner.
    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError> {
        let updated = sqlx::query(
            "UPDATE web_auth SET last_totp_step = $1
             WHERE id = 1 AND (last_totp_step IS NULL OR last_totp_step < $1)",
        )
        .bind(step)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(updated.rows_affected() == 1)
    }

    /// One failure, in a transaction that locks the row first, so concurrent failures
    /// are all counted. While locked, nothing changes and the current state comes back.
    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let row: Option<(i32, Option<chrono::DateTime<chrono::Utc>>)> =
            sqlx::query_as("SELECT failed, locked_until FROM web_auth WHERE id = 1 FOR UPDATE")
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some((failed, locked_until)) = row else {
            return Ok(WebThrottle::default());
        };
        let now_db = to_db(now);
        if locked_until.is_some_and(|until| until > now_db) {
            return Ok(WebThrottle {
                failed: u32::try_from(failed).unwrap_or(0),
                locked_until: locked_until.map(from_db).transpose()?,
            });
        }
        let mut failed = u32::try_from(failed).unwrap_or(0) + 1;
        let mut locked = None;
        if failed >= max_failures {
            locked = Some(
                now.checked_add(jiff::SignedDuration::from_secs(lock_secs))
                    .map_err(|e| backend(format!("lock overflow: {e}")))?,
            );
            failed = 0;
        }
        sqlx::query("UPDATE web_auth SET failed = $1, locked_until = $2 WHERE id = 1")
            .bind(i32::try_from(failed).map_err(|_| backend("failed does not fit"))?)
            .bind(locked.map(to_db))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(WebThrottle {
            failed,
            locked_until: locked,
        })
    }

    async fn clear_web_failures(&self) -> Result<(), StoreError> {
        sqlx::query("UPDATE web_auth SET failed = 0, locked_until = NULL WHERE id = 1")
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    /// One delete: the row is gone once used, so a code works once.
    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError> {
        let deleted = sqlx::query("DELETE FROM web_recovery_codes WHERE code_hash = $1")
            .bind(code_hash)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(deleted.rows_affected() == 1)
    }

    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM web_recovery_codes")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        u32::try_from(count).map_err(|_| backend("too many recovery codes"))
    }

    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        insert_session(session)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        sqlx::query_as::<_, SessionRow>(
            "SELECT token_hash, created_at, last_seen_at, expires_at, stepup_until,
                    show_sensitive, csrf_token
             FROM web_sessions WHERE token_hash = $1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(SessionRow::into_session)
        .transpose()
    }

    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError> {
        sqlx::query("UPDATE web_sessions SET last_seen_at = $2 WHERE token_hash = $1")
            .bind(token_hash)
            .bind(to_db(now))
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError> {
        let updated =
            sqlx::query("UPDATE web_sessions SET show_sensitive = $2 WHERE token_hash = $1")
                .bind(token_hash)
                .bind(on)
                .execute(&self.pool)
                .await
                .map_err(db)?;
        Ok(updated.rows_affected() == 1)
    }

    /// Step-up rotation: the old row goes and the new one comes in one transaction;
    /// a missing old row inserts nothing.
    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let deleted = sqlx::query("DELETE FROM web_sessions WHERE token_hash = $1")
            .bind(old_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if deleted.rows_affected() == 0 {
            // The transaction drops: the rollback leaves nothing inserted.
            return Ok(false);
        }
        insert_session(new).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(true)
    }

    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        let deleted = sqlx::query("DELETE FROM web_sessions WHERE token_hash = $1")
            .bind(token_hash)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(deleted.rows_affected() == 1)
    }

    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError> {
        sqlx::query_as::<_, SessionRow>(
            "SELECT token_hash, created_at, last_seen_at, expires_at, stepup_until,
                    show_sensitive, csrf_token
             FROM web_sessions
             ORDER BY created_at DESC, token_hash ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(SessionRow::into_session)
        .collect()
    }

    /// `^@` is Postgres' starts-with, so a LIKE wildcard inside a prefix cannot match.
    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError> {
        let deleted = sqlx::query("DELETE FROM web_sessions WHERE token_hash ^@ $1")
            .bind(prefix)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(deleted.rows_affected())
    }

    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError> {
        let deleted = sqlx::query("DELETE FROM web_sessions")
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(deleted.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use crate::pool::PgStore;

    /// Migration 0033 creates the three web tables. Needs LETOPIS_TEST_DATABASE_URL;
    /// without it the test prints "skipped" and passes.
    #[tokio::test]
    async fn migration_0033_creates_the_web_tables() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        for table in ["web_auth", "web_recovery_codes", "web_sessions"] {
            let found: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
                .bind(table)
                .fetch_one(&store.pool)
                .await
                .unwrap();
            assert!(found.is_some(), "migration 0033 did not create {table}");
        }
    }

    /// The failed count can never go negative: the CHECK refuses it (SQLSTATE 23514).
    #[tokio::test]
    async fn a_negative_failure_count_is_refused() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        sqlx::query(
            "INSERT INTO web_auth (id, password_hash, failed, updated_at)
             VALUES (1, 'hash', 0, now())",
        )
        .execute(&store.pool)
        .await
        .unwrap();
        let err = sqlx::query("UPDATE web_auth SET failed = -1 WHERE id = 1")
            .execute(&store.pool)
            .await
            .unwrap_err();
        match err {
            sqlx::Error::Database(e) => {
                assert_eq!(e.code().as_deref(), Some("23514"), "a check violation: {e}")
            }
            other => panic!("expected a check violation, got {other:?}"),
        }
    }
}
