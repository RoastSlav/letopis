//! The daily fetch budget. Banks limit background syncs per account per day; the budget
//! counts sync attempts (one sync = balances + one walk, however many continuation pages),
//! per account, per day in the plugin's time zone. The hub's job and the CLI's `sync`
//! command may share the database file, so the check and the increment happen in one
//! conditional `UPDATE` inside `BEGIN IMMEDIATE`.

use jiff::Timestamp;
use sqlx::Row;

use super::run::SyncError;
use crate::store::Store;

/// The scheduled job uses at most this many fetches an account a day, leaving one for a
/// manual `sync`.
pub const JOB_FETCH_LIMIT: u32 = 3;
/// The most fetches an account may use a day; the manual command's limit (the bank's own
/// background limit is about four).
pub const MANUAL_FETCH_LIMIT: u32 = 4;

/// Why an account's sync was not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// Paused until `until`: the provider said when to come back.
    Paused(Timestamp),
    /// The account's fetch limit for the day is used.
    Budget,
}

impl Skip {
    /// Why the account was skipped, for the user's output.
    pub fn text(&self) -> String {
        match self {
            Self::Paused(until) => format!("paused until {until}"),
            Self::Budget => "the daily fetch limit is used".to_owned(),
        }
    }
}

/// Takes one fetch for `account_id` on `day` (the fetch day in the plugin's time zone), at
/// most `limit` a day. A resumed walk counts as a fetch like any other. `Ok(None)` means the
/// fetch was taken; `Ok(Some(skip))` that it was refused and nothing was counted.
pub async fn take_fetch(
    store: &Store,
    account_id: &str,
    day: &str,
    now: Timestamp,
    limit: u32,
) -> Result<Option<Skip>, SyncError> {
    let mut tx = store.begin_write().await?;
    sqlx::query("INSERT OR IGNORE INTO sync_state (account_id) VALUES (?)")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    // One conditional update: a new day starts the count at one; the pause and the day's
    // limit gate the increment, so two processes sharing the file cannot take a slot twice.
    let taken = sqlx::query(
        "UPDATE sync_state \
         SET fetches_today = CASE WHEN fetch_day IS NULL OR fetch_day <> ? THEN 1 \
                                  ELSE fetches_today + 1 END, \
             fetch_day = ? \
         WHERE account_id = ? \
           AND (paused_until IS NULL OR paused_until <= ?) \
           AND (fetch_day IS NULL OR fetch_day <> ? OR fetches_today < ?)",
    )
    .bind(day)
    .bind(day)
    .bind(account_id)
    .bind(now.to_string())
    .bind(day)
    .bind(i64::from(limit))
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    let skip = if taken {
        None
    } else {
        let row = sqlx::query("SELECT paused_until FROM sync_state WHERE account_id = ?")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
        let paused: Option<String> = row.try_get("paused_until")?;
        match paused.and_then(|s| s.parse::<Timestamp>().ok()) {
            Some(until) if until > now => Some(Skip::Paused(until)),
            _ => Some(Skip::Budget),
        }
    };
    tx.commit().await?;
    Ok(skip)
}

/// Marks the `sync_runs` rows still `running` (a process died mid-walk) as `interrupted`.
/// Called when a sync starts, so an unfinished run never waits for a finish that cannot come.
pub async fn mark_interrupted(store: &Store, now: Timestamp) -> Result<u64, SyncError> {
    let done = sqlx::query(
        "UPDATE sync_runs SET outcome = 'interrupted', finished_at = ? WHERE outcome = 'running'",
    )
    .bind(now.to_string())
    .execute(store.pool())
    .await?
    .rows_affected();
    Ok(done)
}
