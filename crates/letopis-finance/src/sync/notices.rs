//! The notices the user gets about a consent: a login that needs redoing, and the
//! thresholds before the consent ends. They never carry amounts or account numbers (security
//! doc: consent expiry is announced in time, without amounts).

use jiff::civil::Date;

use super::run::SyncError;
use crate::store::Store;

/// The days before the consent ends at which the user is told, nearest first.
pub const THRESHOLDS: [i64; 3] = [1, 7, 14];

/// The index into [`THRESHOLDS`] of the notice to send now: the nearest threshold reached
/// (`days <= threshold`) that has not been sent yet (`notified` is in [`THRESHOLDS`] order).
/// `None` when there is nothing to send.
pub fn expiry_threshold(days: i64, notified: &[bool; 3]) -> Option<usize> {
    for (i, t) in THRESHOLDS.iter().enumerate() {
        if days <= *t && !notified[i] {
            return Some(i);
        }
    }
    None
}

/// The expiry notice text: the bank's name and the day the consent ends, no amounts.
pub fn expiry_text(aspsp: &str, ends: Date) -> String {
    format!(
        "Your {aspsp} connection ends on {ends}: run `letopis plugin run finance connect '{aspsp}'` to renew it."
    )
}

/// Marks every reached threshold as notified: the one sent and the larger ones, so they are
/// never sent later.
pub async fn mark_thresholds(
    store: &Store,
    connection_id: &str,
    days: i64,
) -> Result<(), SyncError> {
    let reached = |t: i64| i64::from(days <= t);
    sqlx::query(
        "UPDATE connections SET notified_14 = ?, notified_7 = ?, notified_1 = ? WHERE id = ?",
    )
    .bind(reached(14))
    .bind(reached(7))
    .bind(reached(1))
    .bind(connection_id)
    .execute(store.pool())
    .await?;
    Ok(())
}

/// The re-login notice, as the security doc fixes it: the bank's name and the command to
/// run, nothing else.
pub fn reauth_text(aspsp: &str) -> String {
    format!(
        "Your {aspsp} connection needs a new login: letopis plugin run finance connect '{aspsp}'"
    )
}
