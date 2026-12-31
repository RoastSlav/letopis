//! Pending logins and connections.

use jiff::Timestamp;
use sqlx::{Row, Sqlite, Transaction};

use super::{ConnectionStatus, Store, StoreError, new_id};

/// A started login waiting for the user to come back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuth {
    /// The bank's name.
    pub aspsp: String,
    /// The bank's country.
    pub country: String,
    /// When the login was started.
    pub created_at: Timestamp,
    /// When the consent being asked for would end.
    pub valid_until: Timestamp,
}

/// A connection to store.
#[derive(Clone)]
pub struct NewConnection {
    /// The bank's name.
    pub aspsp: String,
    /// The bank's country.
    pub country: String,
    /// The provider's session id (a secret; never printed).
    pub session_id: String,
    /// When the consent ends.
    pub valid_until: Option<Timestamp>,
    /// `active` or `empty`.
    pub status: ConnectionStatus,
}

impl std::fmt::Debug for NewConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewConnection")
            .field("aspsp", &self.aspsp)
            .field("country", &self.country)
            .field("session_id", &"<redacted>")
            .field("valid_until", &self.valid_until)
            .field("status", &self.status)
            .finish()
    }
}

fn parse_ts(text: &str) -> Result<Timestamp, StoreError> {
    text.parse()
        .map_err(|_| StoreError::Db(sqlx::Error::Decode("bad timestamp".into())))
}

impl Store {
    /// Remembers a started login under `state`.
    pub async fn put_pending(&self, state: &str, pending: &PendingAuth) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO pending_auth (state, aspsp, country, created_at, valid_until) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(state)
        .bind(&pending.aspsp)
        .bind(&pending.country)
        .bind(pending.created_at.to_string())
        .bind(pending.valid_until.to_string())
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The pending login with this state, if any (it stays until [`Store::drop_pending`]).
    pub async fn pending(&self, state: &str) -> Result<Option<PendingAuth>, StoreError> {
        let row = sqlx::query(
            "SELECT aspsp, country, created_at, valid_until FROM pending_auth WHERE state = ?",
        )
        .bind(state)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else { return Ok(None) };
        let created: String = row.try_get("created_at")?;
        let valid: String = row.try_get("valid_until")?;
        Ok(Some(PendingAuth {
            aspsp: row.try_get("aspsp")?,
            country: row.try_get("country")?,
            created_at: parse_ts(&created)?,
            valid_until: parse_ts(&valid)?,
        }))
    }

    /// Inserts a connection; returns its id.
    pub async fn insert_connection(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        c: &NewConnection,
        now: Timestamp,
    ) -> Result<String, StoreError> {
        let id = new_id()?;
        sqlx::query(
            "INSERT INTO connections (id, provider, aspsp, country, session_id, status, \
             valid_until, created_at, authorised_at) \
             VALUES (?, 'enable_banking', ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&c.aspsp)
        .bind(&c.country)
        .bind(&c.session_id)
        .bind(c.status.as_str())
        .bind(c.valid_until.map(|t| t.to_string()))
        .bind(now.to_string())
        .bind(now.to_string())
        .execute(&mut **tx)
        .await?;
        Ok(id)
    }

    /// Marks the bank's older connections `replaced` when none of their accounts stays linked.
    pub async fn replace_older(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        aspsp: &str,
        country: &str,
        keep_id: &str,
    ) -> Result<u64, StoreError> {
        let done = sqlx::query(
            "UPDATE connections SET status = 'replaced' WHERE aspsp = ? AND country = ? \
             AND id <> ? AND status IN ('active', 'empty', 'reauth_required') \
             AND NOT EXISTS (SELECT 1 FROM account_links l WHERE l.connection_id = connections.id \
             AND l.unlinked_at IS NULL)",
        )
        .bind(aspsp)
        .bind(country)
        .bind(keep_id)
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected())
    }

    /// Forgets a pending login (inside the transaction that stores its result).
    pub async fn drop_pending(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        state: &str,
    ) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM pending_auth WHERE state = ?")
            .bind(state)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
