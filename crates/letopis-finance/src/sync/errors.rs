//! What a provider failure means for the run: pause the account, mark the connection for a
//! new login, fail this account and go on with the others, or fail the whole run.

use jiff::{SignedDuration, Timestamp};

use super::run::SyncError;
use crate::provider::ProviderError;
use crate::store::Store;

/// The shortest pause after a rate limit, when the provider did not say how long to wait.
const MIN_PAUSE_SECS: i64 = 6 * 60 * 60;
/// The longest pause, so no answer can overflow the clock.
const MAX_PAUSE_SECS: i64 = 30 * 24 * 60 * 60;

/// What to do after one account's sync failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Pause the account until `until`; the run goes on with the other accounts.
    Pause(Timestamp),
    /// The consent is gone: the connection needs a new login and the user is told once.
    Reauth,
    /// This account failed (a fault that may pass, or an exchange the provider refuses);
    /// the run goes on with the other accounts.
    Fail,
    /// The run cannot go on (the application itself is the problem); the caller fails.
    JobError,
}

/// What `e` means for the run. `InstitutionUnavailable` backs off like `Transient`; an
/// `Invalid` exchange fails the account and is logged; the application's own problems fail
/// the run so the queue retries.
pub fn action_for(e: &SyncError, now: Timestamp) -> Action {
    match e {
        SyncError::Provider(ProviderError::RateLimited { retry_after }) => {
            // A missing header is the normal 429: wait the minimum, never an unbounded span.
            let after = retry_after.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            let secs = after.clamp(MIN_PAUSE_SECS, MAX_PAUSE_SECS);
            let until = now
                .checked_add(SignedDuration::from_secs(secs))
                .unwrap_or(now + SignedDuration::from_secs(MAX_PAUSE_SECS));
            Action::Pause(until)
        }
        SyncError::Provider(ProviderError::ConsentExpired)
        | SyncError::Provider(ProviderError::ConsentRevoked) => Action::Reauth,
        SyncError::Provider(ProviderError::CredentialsInvalid)
        | SyncError::Provider(ProviderError::ApplicationInactive) => Action::JobError,
        SyncError::Provider(_) => Action::Fail,
        SyncError::Store(_) => Action::JobError,
        // A date the zone cannot read is a fault that never passes on its own.
        SyncError::Date(_) => Action::JobError,
    }
}

/// Pauses `account_id` until `until`.
pub async fn apply_pause(
    store: &Store,
    account_id: &str,
    until: Timestamp,
) -> Result<(), SyncError> {
    sqlx::query("UPDATE sync_state SET paused_until = ? WHERE account_id = ?")
        .bind(until.to_string())
        .bind(account_id)
        .execute(store.pool())
        .await?;
    Ok(())
}

/// Marks the connection `reauth_required`: its accounts are skipped until the user runs
/// `connect` again.
pub async fn mark_reauth(store: &Store, connection_id: &str) -> Result<(), SyncError> {
    sqlx::query("UPDATE connections SET status = 'reauth_required' WHERE id = ?")
        .bind(connection_id)
        .execute(store.pool())
        .await?;
    Ok(())
}

/// Records that the connection's re-login notice was sent and accepted by the user's host.
pub async fn mark_reauth_notified(store: &Store, connection_id: &str) -> Result<(), SyncError> {
    sqlx::query("UPDATE connections SET notified_reauth = 1 WHERE id = ?")
        .bind(connection_id)
        .execute(store.pool())
        .await?;
    Ok(())
}
