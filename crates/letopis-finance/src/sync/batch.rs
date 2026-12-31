//! One sync pass over the accounts: the fetch budget, the walk, the error handling and the
//! owner's notices. The `sync` job and the `sync` command both run a pass; they differ only
//! in the day's fetch limit and how notices reach the user.

use std::collections::HashSet;
use std::sync::Mutex;

use async_trait::async_trait;
use jiff::{Timestamp, tz::TimeZone};
use letopis_plugin_sdk::{HostHandle, protocol::LogLevel};
use sqlx::Row;

use super::budget::{mark_interrupted, take_fetch};
use super::errors::{Action, action_for, apply_pause, mark_reauth, mark_reauth_notified};
use super::lock::SyncLock;
use super::money_in::{MoneyIn, run as capture_money_in};
use super::notices::{expiry_text, expiry_threshold, mark_thresholds, reauth_text};
use super::run::{SyncError, sync_account};
use crate::provider::Provider;
use crate::store::Store;

/// One account the pass can walk: its latest live link and its connection's state.
#[derive(Debug, Clone)]
pub struct Target {
    /// The account's id.
    pub account_id: String,
    /// The provider's id for the account under this connection.
    pub uid: String,
    /// The user's name for the account: its label, else the bank's name.
    pub name: String,
    /// The connection's id.
    pub connection_id: String,
    /// The bank's name.
    pub aspsp: String,
    /// When the consent ends, when the connection knows.
    pub valid_until: Option<Timestamp>,
    /// The expiry thresholds already notified, in [`THRESHOLDS`] order (1, 7, 14).
    pub notified: [bool; 3],
}

/// The accounts to sync: active accounts whose latest live link's connection is `active`
/// and still holds a session. A connection without a session id or `disconnected` is out;
/// so is one marked `reauth_required`, until the user connects again.
pub async fn targets(store: &Store) -> Result<Vec<Target>, SyncError> {
    let rows = sqlx::query(
        "SELECT a.id AS account_id, a.label, a.name, l.uid, l.connection_id, c.aspsp, \
                c.valid_until, c.notified_14, c.notified_7, c.notified_1 \
         FROM accounts a \
         JOIN account_links l ON l.account_id = a.id AND l.unlinked_at IS NULL \
         JOIN connections c ON c.id = l.connection_id \
         WHERE a.status = 'active' AND c.status = 'active' AND c.session_id IS NOT NULL \
         ORDER BY a.created_at, a.rowid, l.linked_at DESC, l.rowid DESC",
    )
    .fetch_all(store.pool())
    .await?;
    let mut out: Vec<Target> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for r in &rows {
        let account_id: String = r.try_get("account_id")?;
        // Links come newest first per account: the first row is the account's live link.
        if !seen.insert(account_id.clone()) {
            continue;
        }
        let label: Option<String> = r.try_get("label")?;
        let name: String = r.try_get("name")?;
        out.push(Target {
            account_id,
            uid: r.try_get("uid")?,
            name: label.unwrap_or(name),
            connection_id: r.try_get("connection_id")?,
            aspsp: r.try_get("aspsp")?,
            valid_until: r
                .try_get::<Option<String>, _>("valid_until")?
                .and_then(|s| s.parse().ok()),
            notified: [
                r.try_get::<i64, _>("notified_1")? != 0,
                r.try_get::<i64, _>("notified_7")? != 0,
                r.try_get::<i64, _>("notified_14")? != 0,
            ],
        });
    }
    Ok(out)
}

/// How a notice reaches the user.
#[async_trait]
pub trait Sink: Send + Sync {
    /// Hand `text` to the user; `Ok(true)` when it reached them.
    async fn send(&self, text: &str) -> Result<bool, SyncError>;
    /// Whether a notice that reached the user is recorded as notified. The job records;
    /// the CLI prints and records nothing.
    fn record(&self) -> bool {
        false
    }
}

/// The job's sink: `notify` through the host. A notice that could not be sent is logged and
/// left unrecorded, so the next run tries again.
pub struct HostSink<'a> {
    host: &'a HostHandle,
}

impl<'a> HostSink<'a> {
    /// A sink over the host handle.
    pub fn new(host: &'a HostHandle) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Sink for HostSink<'_> {
    async fn send(&self, text: &str) -> Result<bool, SyncError> {
        match self.host.notify(text).await {
            Ok(()) => Ok(true),
            Err(e) => {
                self.host.log(
                    LogLevel::Warn,
                    &format!("a finance notice could not be sent: {e}"),
                );
                Ok(false)
            }
        }
    }
    fn record(&self) -> bool {
        true
    }
}

/// The CLI's sink: collects the notice text into the command's output; records nothing as
/// notified.
pub struct CollectSink<'a> {
    lines: &'a Mutex<Vec<String>>,
}

impl<'a> CollectSink<'a> {
    /// A sink that collects notices into `lines`.
    pub fn new(lines: &'a Mutex<Vec<String>>) -> Self {
        Self { lines }
    }
}

#[async_trait]
impl Sink for CollectSink<'_> {
    async fn send(&self, text: &str) -> Result<bool, SyncError> {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(text.to_owned());
        Ok(true)
    }
}

/// What one sync pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// A sync pass was already running: nothing was done.
    pub busy: bool,
    /// Accounts the pass attempted (synced or failed).
    pub attempted: u32,
    /// Rows first seen, across the accounts.
    pub new: u32,
    /// Stored rows changed, across the accounts.
    pub updated: u32,
    /// Accounts not synced: paused, over the day's limit, or the connection needs a new
    /// login.
    pub skipped: u32,
    /// One line per account, for the CLI's output.
    pub lines: Vec<String>,
}

/// What a pass says when another one holds the lock.
const BUSY: &str = "a sync is already running";

impl Outcome {
    /// The job's one-line summary.
    pub fn summary(&self) -> String {
        if self.busy {
            return format!("{BUSY}; skipped");
        }
        format!(
            "{} accounts: +{} new, {} updated; {} skipped",
            self.attempted, self.new, self.updated, self.skipped
        )
    }
}

/// Sends the re-login notice for every `reauth_required` connection whose notice is not
/// recorded as sent, and records it when the sink accepted it. Job path only (a sink that
/// records): a CLI pass marks the connection and prints, and the next job pass announces it.
/// A notice that could not be sent stays unrecorded, so it is retried and never lost.
pub async fn sweep_reauth_notices(store: &Store, sink: &dyn Sink) -> Result<u32, SyncError> {
    if !sink.record() {
        return Ok(0);
    }
    let rows = sqlx::query(
        "SELECT id, aspsp FROM connections WHERE status = 'reauth_required' \
         AND notified_reauth = 0",
    )
    .fetch_all(store.pool())
    .await?;
    let mut sent = 0;
    for r in &rows {
        let id: String = r.try_get("id")?;
        let aspsp: String = r.try_get("aspsp")?;
        if sink.send(&reauth_text(&aspsp)).await? {
            mark_reauth_notified(store, &id).await?;
            sent += 1;
        }
    }
    Ok(sent)
}

/// Checks the connection's consent expiry once per pass: at the nearest threshold reached
/// and not yet notified, the user is told; the reached thresholds are then marked. The
/// notice text carries no amounts.
async fn check_expiry(
    store: &Store,
    t: &Target,
    now: Timestamp,
    tz: &TimeZone,
    sink: &dyn Sink,
) -> Result<(), SyncError> {
    let Some(valid_until) = t.valid_until else {
        return Ok(());
    };
    let today = tz.to_datetime(now).date();
    let ends = tz.to_datetime(valid_until).date();
    let days = ends
        .since(today)
        .map_or(i64::MAX, |s| i64::from(s.get_days()));
    if days < 0 {
        // The consent has ended: that connection gets the re-login path, not a notice about
        // a past date.
        return Ok(());
    }
    if expiry_threshold(days, &t.notified).is_none() {
        return Ok(());
    }
    if sink.send(&expiry_text(&t.aspsp, ends)).await? && sink.record() {
        mark_thresholds(store, &t.connection_id, days).await?;
    }
    Ok(())
}

/// Runs one sync pass: every target account, or just `only` (an account id), within the
/// day's fetch `limit`. One pass at a time: a pass that finds `sync.lock` held changes
/// nothing and reports `busy`. A consent failure marks its connection `reauth_required` and
/// the user is told once per connection; the pass goes on with the other accounts. A rate
/// limit pauses the account; `Transient`, `InstitutionUnavailable` and `Invalid` fail one
/// account and are logged; the application's own problems fail the pass. `money` is the
/// money-in step's input: after each account's run the step turns booked credits into
/// captures, except when the run began with the account un-backfilled (the first backfill
/// makes none). A step that fails is logged as its account's line; the sync itself stands.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per thing the pass runs on: the store, the provider, the day, the scope, the sink and the money-in step"
)]
pub async fn run_batch(
    store: &Store,
    provider: &dyn Provider,
    now: Timestamp,
    tz: &TimeZone,
    limit: u32,
    only: Option<&str>,
    sink: &dyn Sink,
    money: Option<&MoneyIn<'_>>,
) -> Result<Outcome, SyncError> {
    // One pass at a time: a pass that finds the lock held changes nothing and says so. The
    // lock is held until the pass ends, however it ends.
    let Some(_pass) = SyncLock::try_acquire(store.data_dir())? else {
        return Ok(Outcome {
            busy: true,
            lines: vec![BUSY.to_owned()],
            ..Outcome::default()
        });
    };
    mark_interrupted(store, now).await?;
    sweep_reauth_notices(store, sink).await?;
    let mut targets = targets(store).await?;
    if let Some(id) = only {
        targets.retain(|t| t.account_id == id);
        if targets.is_empty() {
            let mut out = Outcome::default();
            out.lines
                .push("that account has no active connection to sync".to_owned());
            return Ok(out);
        }
    }
    let day = tz.to_datetime(now).date().to_string();
    let mut out = Outcome::default();
    let mut reauthed: HashSet<String> = HashSet::new();
    let mut expiry_checked: HashSet<String> = HashSet::new();
    for t in &targets {
        if reauthed.contains(&t.connection_id) {
            out.skipped += 1;
            out.lines.push(format!(
                "{}: skipped (the connection needs a new login)",
                t.name
            ));
            continue;
        }
        if expiry_checked.insert(t.connection_id.clone()) {
            check_expiry(store, t, now, tz, sink).await?;
        }
        if let Some(skip) = take_fetch(store, &t.account_id, &day, now, limit).await? {
            out.skipped += 1;
            out.lines
                .push(format!("{}: skipped ({})", t.name, skip.text()));
            continue;
        }
        out.attempted += 1;
        match sync_account(store, provider, &t.account_id, &t.uid, now, tz).await {
            Ok(report) => {
                out.new += report.counts.new;
                out.updated += report.counts.updated;
                out.lines.push(format!(
                    "{}: +{} new, {} updated, {} unchanged",
                    t.name, report.counts.new, report.counts.updated, report.counts.unchanged
                ));
                if let Some(money) = money
                    && report.backfilled_before
                    && let Err(e) =
                        capture_money_in(store, &t.account_id, &report.counts.new_ids, money, tz)
                            .await
                {
                    out.lines
                        .push(format!("{}: money-in captures failed ({e})", t.name));
                }
            }
            Err(e) => match action_for(&e, now) {
                Action::Pause(until) => {
                    apply_pause(store, &t.account_id, until).await?;
                    out.lines
                        .push(format!("{}: rate limited; paused until {until}", t.name));
                }
                Action::Reauth => {
                    mark_reauth(store, &t.connection_id).await?;
                    reauthed.insert(t.connection_id.clone());
                    // Once per connection per run: the status change keeps the next run
                    // away until the user connects again. A notice the host did not take
                    // stays unrecorded and the next pass sends it.
                    if sink.send(&reauth_text(&t.aspsp)).await? && sink.record() {
                        mark_reauth_notified(store, &t.connection_id).await?;
                    }
                    out.lines.push(format!("{}: needs a new login", t.name));
                }
                Action::Fail => out.lines.push(format!("{}: failed ({e})", t.name)),
                Action::JobError => return Err(e),
            },
        }
    }
    Ok(out)
}
