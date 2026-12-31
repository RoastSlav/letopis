//! One account's sync: balances, then one walk over the transaction pages.
//!
//! The cursor lives in `sync_state`: each page is applied in its own transaction together
//! with the saved continuation key, so an interrupted walk resumes where it stopped.
//! `covered_until` and `backfilled` change only when a walk completes. One call is one
//! fetch for the daily budget (F3b counts it): banks limit sync attempts per account, not
//! pages.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use sqlx::Row;

use super::ingest::{Counts, Seen, ingest_page, store_raw};
use super::reconcile::age_out_pending;
use crate::provider::{Provider, ProviderError, TxQuery};
use crate::store::{Store, StoreError, mark_transfers, new_id};

/// Days re-read before `covered_until`, so late changes to recent rows are caught.
const OVERLAP_DAYS: i32 = 10;
/// Pending rows younger than this are never aged out.
const PENDING_GRACE_DAYS: i32 = 10;
/// A walk longer than this many pages is a provider fault.
const MAX_PAGES: u32 = 500;

/// Why an account's sync stopped.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// The local store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The provider refused or failed.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// A date or time could not be read in the plugin's zone.
    #[error("the booking date is not valid: {0}")]
    Date(#[from] jiff::Error),
}

impl From<sqlx::Error> for SyncError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.into())
    }
}

/// What one account's sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// The run's id in `sync_runs`.
    pub run_id: String,
    /// What the walk did to the stored rows (`new_ids`: the rows first seen in this run).
    pub counts: Counts,
    /// Balances stored.
    pub balances: u32,
    /// Pages fetched.
    pub pages: u32,
    /// Pending rows that became `other`.
    pub aged_out: u64,
    /// Whether the account was backfilled when this run began: the first backfill makes
    /// no money-in captures.
    pub backfilled_before: bool,
}

struct State {
    covered_until: Option<Date>,
    backfilled: bool,
    continuation: Option<String>,
    walk_started: Option<Timestamp>,
}

async fn load_state(store: &Store, account_id: &str) -> Result<State, SyncError> {
    let row = sqlx::query(
        "SELECT covered_until, backfilled, continuation, walk_started FROM sync_state \
         WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_optional(store.pool())
    .await?;
    let Some(r) = row else {
        return Ok(State {
            covered_until: None,
            backfilled: false,
            continuation: None,
            walk_started: None,
        });
    };
    let covered: Option<String> = r.try_get("covered_until")?;
    let started: Option<String> = r.try_get("walk_started")?;
    Ok(State {
        covered_until: covered.and_then(|s| s.parse().ok()),
        backfilled: r.try_get::<i64, _>("backfilled")? != 0,
        continuation: r.try_get("continuation")?,
        walk_started: started.and_then(|s| s.parse().ok()),
    })
}

/// Fills the account's missing `iban_hash` with one `account_details` call, then marks
/// own transfers with the user's known hashes. An account whose hash is already stored
/// is left untouched; a details answer without an IBAN, or any details failure other than
/// a rate limit, leaves the hash missing for the next sync to try again — the walk goes
/// on, so no transactions or balances are lost to the fill. A rate limit fails the run
/// like any other call's.
async fn fill_iban_hash(
    store: &Store,
    provider: &dyn Provider,
    account_id: &str,
    uid: &str,
) -> Result<(), SyncError> {
    let row = sqlx::query("SELECT iban_hash FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(store.pool())
        .await?;
    let Some(r) = row else {
        return Ok(());
    };
    let stored: Option<String> = r.try_get("iban_hash")?;
    if stored.is_some() {
        return Ok(());
    }
    let details = match provider.account_details(uid).await {
        Ok(details) => details,
        Err(e @ ProviderError::RateLimited { .. }) => return Err(e.into()),
        Err(_) => return Ok(()),
    };
    let Some(hash) = details.iban_hash else {
        return Ok(());
    };
    let mut tx = store.begin_write().await?;
    sqlx::query(
        "UPDATE accounts SET iban_hash = ?, iban_masked = COALESCE(?, iban_masked) WHERE id = ?",
    )
    .bind(&hash)
    .bind(&details.iban_masked)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    mark_transfers(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Syncs one account: stores its balances, then walks its transactions. `uid` is the
/// provider's id for the account; `now` is the time of this fetch and `tz` the plugin's time
/// zone (the fetch day). A failure is recorded in `sync_runs` and returned; the cursor stays
/// where the last stored page left it.
pub async fn sync_account(
    store: &Store,
    provider: &dyn Provider,
    account_id: &str,
    uid: &str,
    now: Timestamp,
    tz: &TimeZone,
) -> Result<SyncReport, SyncError> {
    let run_id = new_id()?;
    let mut tx = store.begin_write().await?;
    sqlx::query("INSERT OR IGNORE INTO sync_state (account_id) VALUES (?)")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE sync_state SET last_attempt = ? WHERE account_id = ?")
        .bind(now.to_string())
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO sync_runs (id, started_at, account_id, outcome) VALUES (?, ?, ?, 'running')",
    )
    .bind(&run_id)
    .bind(now.to_string())
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let result = walk(store, provider, account_id, uid, now, tz, &run_id).await;
    let mut tx = store.begin_write().await?;
    let (outcome, error, counts) = match &result {
        Ok(r) => ("ok", None, r.counts.clone()),
        // A rate limit is its own outcome: the run stopped to wait, not to retry.
        Err(e) if matches!(e, SyncError::Provider(ProviderError::RateLimited { .. })) => {
            ("rate_limited", Some(e.to_string()), Counts::default())
        }
        Err(e) => ("failed", Some(e.to_string()), Counts::default()),
    };
    sqlx::query(
        "UPDATE sync_runs SET finished_at = ?, outcome = ?, new_count = ?, updated_count = ?, \
         unchanged_count = ?, error = ? WHERE id = ?",
    )
    .bind(now.to_string())
    .bind(outcome)
    .bind(i64::from(counts.new))
    .bind(i64::from(counts.updated))
    .bind(i64::from(counts.unchanged))
    .bind(error)
    .bind(&run_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    result
}

async fn walk(
    store: &Store,
    provider: &dyn Provider,
    account_id: &str,
    uid: &str,
    now: Timestamp,
    tz: &TimeZone,
    run_id: &str,
) -> Result<SyncReport, SyncError> {
    let mut report = SyncReport {
        run_id: run_id.to_owned(),
        ..SyncReport::default()
    };
    fill_iban_hash(store, provider, account_id, uid).await?;
    let balances = provider.balances(uid).await?;
    let mut tx = store.begin_write().await?;
    for b in &balances {
        let raw = store_raw(&mut tx, account_id, "balance", None, &b.raw, now, run_id).await?;
        sqlx::query(
            "INSERT INTO balance_snapshots (id, account_id, kind, amount, currency, \
             reference_date, fetched_at, raw_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(new_id()?)
        .bind(account_id)
        .bind(balance_kind(&b.kind_raw))
        .bind(b.amount.to_string())
        .bind(&b.currency)
        .bind(b.reference_date.map(|d| d.to_string()))
        .bind(now.to_string())
        .bind(raw)
        .execute(&mut *tx)
        .await?;
        report.balances += 1;
    }
    tx.commit().await?;

    let state = load_state(store, account_id).await?;
    report.backfilled_before = state.backfilled;
    let resumed = state.continuation.is_some() && state.walk_started.is_some();
    let walk_started = state.walk_started.filter(|_| resumed).unwrap_or(now);
    let mut key = state.continuation.filter(|_| resumed);
    let mut seen = Seen::new(resumed.then_some(walk_started));
    if !resumed {
        save_cursor(store, account_id, None, Some(walk_started)).await?;
    }
    let date_from = if state.backfilled {
        state
            .covered_until
            .and_then(|d| d.checked_sub(OVERLAP_DAYS.days()).ok())
    } else {
        None
    };
    let strategy = if state.backfilled {
        "default"
    } else {
        "longest"
    };

    let mut restarted = false;
    loop {
        let query = TxQuery {
            date_from,
            date_to: None,
            strategy: Some(strategy.to_owned()),
            continuation_key: key.clone(),
        };
        let page = match provider.transactions(uid, query).await {
            Ok(p) => p,
            Err(ProviderError::WrongContinuation) if !restarted => {
                // The key went stale: start the walk again, once.
                restarted = true;
                key = None;
                // The walk keeps its original start: rows stored since then still count
                // as this walk's.
                seen = Seen::new(None);
                // The pass counts from here on; rows the abandoned pass already counted
                // are counted again by this one, so start the counts fresh (the new rows
                // are recounted from the stored rows at the end of the walk).
                report.counts = Counts::default();
                save_cursor(store, account_id, None, Some(walk_started)).await?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        report.pages += 1;
        let mut tx = store.begin_write().await?;
        let counts = ingest_page(
            &mut tx,
            account_id,
            run_id,
            &page.transactions,
            &mut seen,
            now,
        )
        .await?;
        sqlx::query("UPDATE sync_state SET continuation = ? WHERE account_id = ?")
            .bind(&page.continuation_key)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        report.counts.add(counts);
        match page.continuation_key {
            Some(next) if report.pages < MAX_PAGES && Some(&next) != key.as_ref() => {
                key = Some(next);
            }
            Some(_) => {
                return Err(ProviderError::Invalid("the walk does not end".into()).into());
            }
            None => break,
        }
    }

    let today = tz.to_datetime(now).date();
    let yesterday = today.checked_sub(1.day()).unwrap_or(today);
    let cutoff = today
        .checked_sub(PENDING_GRACE_DAYS.days())
        .unwrap_or(today);
    let mut tx = store.begin_write().await?;
    report.aged_out = age_out_pending(&mut tx, account_id, walk_started, date_from, cutoff).await?;
    let covered = state.covered_until.map_or(yesterday, |c| c.max(yesterday));
    sqlx::query(
        "UPDATE sync_state SET covered_until = ?, backfilled = 1, continuation = NULL, \
         walk_started = NULL, last_success = ? WHERE account_id = ?",
    )
    .bind(covered.to_string())
    .bind(now.to_string())
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    // Rows the walk stored are own transfers when their counterparty hashes to one of the
    // owner's accounts (the hashes may have been filled during this very run).
    mark_transfers(&mut tx).await?;
    // New rows are reported per completed walk: everything first seen since the walk began,
    // including rows stored by an interrupted earlier run or before a restart.
    let rows = sqlx::query(
        "SELECT id, first_seen FROM transactions WHERE account_id = ? ORDER BY first_seen, rowid",
    )
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut new_ids = Vec::new();
    for r in &rows {
        let first: String = r.try_get("first_seen")?;
        if first.parse::<Timestamp>().is_ok_and(|t| t >= walk_started) {
            new_ids.push(r.try_get("id")?);
        }
    }
    report.counts.new = u32::try_from(new_ids.len()).unwrap_or(u32::MAX);
    report.counts.new_ids = new_ids;
    tx.commit().await?;
    Ok(report)
}

async fn save_cursor(
    store: &Store,
    account_id: &str,
    continuation: Option<&str>,
    walk_started: Option<Timestamp>,
) -> Result<(), SyncError> {
    sqlx::query("UPDATE sync_state SET continuation = ?, walk_started = ? WHERE account_id = ?")
        .bind(continuation)
        .bind(walk_started.map(|t| t.to_string()))
        .bind(account_id)
        .execute(store.pool())
        .await?;
    Ok(())
}

/// The stored kind for a provider's balance type: booked, available or other (the raw type
/// stays in the raw record).
fn balance_kind(raw: &str) -> &'static str {
    match raw {
        "CLBD" | "ITBD" => "booked",
        "CLAV" | "ITAV" | "XPCD" => "available",
        _ => "other",
    }
}
