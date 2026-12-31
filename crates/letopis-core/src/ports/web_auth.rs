//! The web login's storage port: credentials, the TOTP step, the throttle,
//! the recovery codes and the sessions. One row of credentials, not knowledge.

use crate::error::StoreError;
use crate::web_auth::{WebCredentials, WebSession, WebThrottle};
use async_trait::async_trait;
use jiff::Timestamp;

/// The web login's storage: the credentials row with its recovery codes, and the
/// sessions. Implemented by the Postgres store and the memory store; the contract is
/// the `web_auth` group in the store contract.
#[async_trait]
pub trait WebAuthRepo: Send + Sync {
    /// The single credentials row; `None` before init.
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError>;

    /// Init or reset in one transaction: the new password hash, `last_totp_step = NULL`,
    /// `failed = 0`, `locked_until = NULL`, `updated_at = now`; every recovery code
    /// replaced with `recovery_hashes`; every session deleted.
    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError>;

    /// Compare-and-set the accepted TOTP step: `true` only when the stored step is
    /// `NULL` or strictly smaller, and there is a credentials row.
    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError>;

    /// One failed login. While locked, nothing changes and the current state comes back;
    /// otherwise `failed` goes up by one, and at `max_failures` the row locks until
    /// `now + lock_secs` and `failed` resets to 0. No credentials row: a no-op.
    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError>;

    /// `failed = 0`, `locked_until = NULL` (a successful login).
    async fn clear_web_failures(&self) -> Result<(), StoreError>;

    /// Deletes one recovery code; `true` when it existed (a code works once).
    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError>;

    /// How many recovery codes are left.
    async fn recovery_codes_left(&self) -> Result<u32, StoreError>;

    /// Stores a session.
    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError>;

    /// The session of one token hash.
    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError>;

    /// Sets `last_seen_at` (the idle deadline is computed from it by the caller).
    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError>;

    /// Sets `show_sensitive`; `false` when the session does not exist.
    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError>;

    /// Step-up rotates the session: deletes the old row and inserts the new one in one
    /// transaction; `false` (and nothing inserted) when the old row does not exist.
    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError>;

    /// Deletes one session; `true` when it existed.
    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError>;

    /// Every session, newest `created_at` first (ties: `token_hash` ascending).
    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError>;

    /// Deletes the sessions whose hash starts with the lowercase-hex `prefix`; the
    /// count deleted (the CLI refuses a prefix shorter than 6 before calling).
    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError>;

    /// Deletes every session; the count deleted.
    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError>;
}
