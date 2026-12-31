//! The monthly budget: the soft number, the opt-in hard cap and the
//! once-a-month warning past 80% of it. The: **no hard
//! cap by default** — price and log everything, warn at 80% of a soft number; a hard
//! cap is opt-in.
//!
//! The [`BudgetGuard`] implements the [`BudgetGate`](letopis_core::ports::BudgetGate)
//! port the router consults: it keeps the month's spend as a cached running total —
//! refreshed from the store at most every five minutes, plus what noted calls add in
//! between — and the local month is the clock's time zone, so the boundary is the
//! user's midnight, not UTC's.

use crate::deps::Store;
use crate::error::EngineError;
use crate::home::send_home;
use async_trait::async_trait;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use letopis_core::chat::{ChannelRef, Outbound, Push, PushPriority};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::job::Job;
use letopis_core::model::{Cost, ModelCall, Role};
use letopis_core::ports::{BudgetGate, BudgetRefusal, ChatGateway, Clock, Notifier};
use letopis_core::pricing::CostSource;
use std::sync::Arc;
use tokio::sync::Mutex;

/// The `kv` key prefix the once-a-month warning is marked under: the month's
/// `budget:warned:<YYYY-MM>`. The value carries `at` (when), `micro_usd`
/// (the spend) and `text` — the warning line itself, so the morning message can echo
/// it without the budget settings. An older mark has no `text`;
/// the morning then says nothing about the budget.
pub const WARNED_PREFIX: &str = "budget:warned:";
/// How long the month's spend stays cached before the store is read again.
const SPEND_TTL: SignedDuration = SignedDuration::from_secs(300);
/// The percentage of the soft number the warning fires at (80%).
const WARN_AT_PERCENT: u64 = 80;
/// Longest the warning line may be: short status lines in chat are capped at 200
/// characters (R13).
const LINE_CAP: usize = 200;
/// How long a job waits after the monthly budget refused a call
/// (captures wait in the queue): an hour, without burning an attempt.
pub const BUDGET_WAIT: SignedDuration = SignedDuration::from_hours(1);

/// When a job should come back after the monthly budget refused a call:
/// an hour after `now`.
#[must_use]
pub fn budget_wait_until(now: Timestamp) -> Timestamp {
    now.checked_add(BUDGET_WAIT).unwrap_or(now)
}

mod outage;
pub use outage::{
    OUTAGE_WAIT, OUTAGE_WAIT_CAP, OUTAGE_WAIT_MAX, outage_backoff, outage_wait_expired,
    outage_wait_until,
};

/// The start of the month of `now`, at midnight in the user's time zone:
/// the spend line of `/status` and the [`BudgetGuard`] both start there, and
/// the usage page's "This month" line reads it too.
pub fn month_start(now: Timestamp, tz: &TimeZone) -> Timestamp {
    let date = now.to_zoned_datetime(tz.clone()).date().first_of_month();
    tz.to_timestamp(Time::MIN.to_datetime(date)).unwrap_or(now)
}

/// The monthly budget settings, plain values from the configuration (the engine
/// cannot depend on `letopis-config`, so the hub copies them here).
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetSettings {
    /// The soft monthly number in USD: the baseline of the report and of the warning
    /// that fires at 80% of it (`[budget] monthly_usd`).
    pub monthly_usd: f64,
    /// Whether cloud calls are refused once the month is over the cap
    /// (`[budget] hard_cap`; opt-in, off by default).
    pub hard_cap: bool,
    /// The share of the month kept for interactive work: with the hard cap on,
    /// background roles are refused once spend reaches
    /// `monthly_usd × (1 − background_reserve)` (`[budget] background_reserve`).
    pub background_reserve: f64,
}

/// The month's spend as the guard holds it.
#[derive(Debug, Clone)]
struct Spend {
    /// The local month (`YYYY-MM`) these numbers are for.
    month: String,
    /// Priced micro-USD spent this month: a running total — the store is read at most
    /// every [`SPEND_TTL`], and noted calls add to it in between.
    micro_usd: u64,
    /// Cloud calls this month nothing could price (`cost_source = 'unpriced'`).
    unpriced: u64,
    /// Whether the month's warning was already marked in this process:
    /// `check_warning` then skips the `kv` read on every call past
    /// 80%. Carried across same-month refreshes; a new month starts unmarked.
    warned: bool,
    /// When the store was last read for this month.
    refreshed_at: Timestamp,
}

/// The monthly budget guard: the engine's [`BudgetGate`] implementation.
/// It answers the router's cloud verdicts from the cached month spend, notes every
/// recorded call, and sends the once-a-month warning to the user's channel and —
/// when a notifier is set — as an ntfy push.
pub struct BudgetGuard {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    chat: Arc<dyn ChatGateway>,
    notifier: Option<Arc<dyn Notifier>>,
    home: Vec<ChannelRef>,
    settings: BudgetSettings,
    /// The cached month spend, behind a lock the whole note/verdict path holds: the
    /// warning check (read the key, mark it, send) is serialized within the process,
    /// so the warning goes out at most once a month.
    spend: Mutex<Option<Spend>>,
    /// The month for which the "unmeasurable" warning was already logged:
    /// once a month, not once per call.
    unmeasurable_warned: Mutex<String>,
}

impl BudgetGuard {
    /// A guard over the store ports, the clock, the chat gateway and — when set —
    /// the notifier and the user's channel.
    #[must_use]
    pub fn new(
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        chat: Arc<dyn ChatGateway>,
        notifier: Option<Arc<dyn Notifier>>,
        home: Vec<ChannelRef>,
        settings: BudgetSettings,
    ) -> Self {
        Self {
            store,
            clock,
            chat,
            notifier,
            home,
            settings,
            spend: Mutex::new(None),
            unmeasurable_warned: Mutex::new(String::new()),
        }
    }

    /// The local month key (`YYYY-MM`) of `now`, in the user's time zone.
    fn month(&self, now: Timestamp) -> String {
        now.to_zoned_datetime(self.clock.time_zone())
            .date()
            .strftime("%Y-%m")
            .to_string()
    }

    /// The start of the month of `now`, at midnight in the user's time zone — the
    /// same computation `/status` uses for its spend line.
    fn month_start(&self, now: Timestamp) -> Timestamp {
        month_start(now, &self.clock.time_zone())
    }

    /// The soft number in micro-USD.
    fn monthly_micro(&self) -> u64 {
        micro_from_usd(self.settings.monthly_usd)
    }

    /// The warning threshold in micro-USD: 80% of the soft number.
    fn warn_threshold_micro(&self) -> u64 {
        self.monthly_micro()
            .saturating_mul(WARN_AT_PERCENT)
            .div_ceil(100)
    }

    /// The background threshold in micro-USD: `monthly_usd × (1 − background_reserve)`,
    /// rounded up — a fraction of a micro-USD counts as spent.
    fn background_threshold_micro(&self) -> u64 {
        micro_from_usd(self.settings.monthly_usd * (1.0 - self.settings.background_reserve))
    }

    /// Whether the role is a background role: the tidy pass and the
    /// Dreaming sample grader — both stop at the background reserve
    /// when the hard cap is on, keeping the month's share for interactive work.
    fn is_background(role: Role) -> bool {
        matches!(role, Role::Tidy | Role::Grader)
    }

    /// Brings the cached spend up to date: reads the store when the month changed or
    /// the cache is older than [`SPEND_TTL`]. A store failure keeps a same-month
    /// cache (stale beats blind) and fails when there is none — the caller then
    /// refuses cloud calls (fail-closed).
    async fn refresh(&self, spend: &mut Option<Spend>, now: Timestamp) -> Result<(), StoreError> {
        let month = self.month(now);
        // A fresh, same-month cache needs no read.
        if let Some(cached) = spend.as_ref()
            && cached.month == month
            && cached
                .refreshed_at
                .checked_add(SPEND_TTL)
                .is_ok_and(|until| until > now)
        {
            return Ok(());
        }
        match self.store.call_spend(self.month_start(now)).await {
            Ok(call_spend) => {
                // The month's `warned` flag survives a same-month
                // refresh, so the next call past 80% still skips the `kv` read.
                let warned = spend
                    .as_ref()
                    .is_some_and(|cached| cached.month == month && cached.warned);
                *spend = Some(Spend {
                    month,
                    micro_usd: call_spend.micro_usd,
                    unpriced: call_spend.unpriced,
                    warned,
                    refreshed_at: now,
                });
                Ok(())
            }
            Err(error) => {
                // A store blip keeps a same-month cache until the next attempt; with
                // none there is nothing to go on, and the error travels.
                if spend.as_ref().is_some_and(|cached| cached.month == month) {
                    tracing::warn!(
                        error = %error,
                        "could not refresh the month's spend; keeping the cached numbers"
                    );
                    return Ok(());
                }
                Err(error)
            }
        }
    }

    /// The warning check: past 80% of the soft number and not yet warned
    /// this month, mark the month's key — first, so the warning goes out at most once
    /// even if the send fails or the hub dies mid-send — then send it to the chat and
    /// the push. The month's `warned` flag short-circuits the whole
    /// check once the month is marked in this process, so the `kv` key is not read on
    /// every call past 80%.
    async fn check_warning(&self, spend: &mut Spend, now: Timestamp) {
        if spend.micro_usd < self.warn_threshold_micro() {
            return;
        }
        if spend.warned {
            return; // already warned this month, marked in this process
        }
        let key = warned_key(&spend.month);
        match self.store.kv_get(&key).await {
            Ok(Some(_)) => {
                // Already warned this month (another process or an earlier run):
                // remember it so the next call skips the read.
                spend.warned = true;
                return;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "could not check the budget warning; it waits for the next call"
                );
                return;
            }
        }
        let text = self.warning_text(spend.micro_usd);
        // The line itself travels with the mark, so the morning message can echo it
        // without the budget settings the guard holds.
        let value = serde_json::json!({
            "at": now.to_string(),
            "micro_usd": spend.micro_usd,
            "text": text,
        });
        if let Err(error) = self.store.kv_set(&key, &value).await {
            tracing::warn!(
                error = %error,
                "could not mark the budget warning; it waits for the next call"
            );
            return;
        }
        spend.warned = true;
        self.send_warning(&text).await;
    }

    /// The warning line: "Cloud spend this month: $16.20 of $20 (81%).",
    /// capped at [`LINE_CAP`] characters, char-safely (R13).
    fn warning_text(&self, micro_usd: u64) -> String {
        let spent = micro_usd as f64 / 1_000_000.0;
        let percent = if self.settings.monthly_usd > 0.0 {
            (spent / self.settings.monthly_usd * 100.0).round() as u64
        } else {
            0
        };
        let text = format!(
            "Cloud spend this month: ${spent:.2} of ${} ({percent}%).",
            trim_usd(self.settings.monthly_usd)
        );
        text.chars().take(LINE_CAP).collect()
    }

    /// Sends the warning to the user's channel and — when a notifier is set — as an
    /// ntfy push. Failures are logged, never fatal: the month is marked either
    /// way, so the warning is not sent twice.
    async fn send_warning(&self, text: &str) {
        if self.home.is_empty() {
            tracing::warn!("no home channel; the budget warning went out as a push only");
        } else if let Err(error) = send_home(&*self.chat, &self.home, |home| {
            Outbound::text(home.clone(), text)
        })
        .await
        {
            tracing::error!(error = %error, "could not send the budget warning");
        }
        if let Some(notifier) = &self.notifier {
            let push = Push {
                title: "Budget".to_string(),
                body: text.to_string(),
                priority: PushPriority::Normal,
            };
            if let Err(error) = notifier.push(&push).await {
                tracing::warn!(error = %error, "could not push the budget warning");
            }
        }
    }

    /// Logs that the month turned unmeasurable — an answered cloud response nothing
    /// could price, or a spend that cannot be read — **once** a month:
    /// not once per refused call. A new month starts a new warning.
    async fn warn_unmeasurable_once(&self, month: &str) {
        let mut warned = self.unmeasurable_warned.lock().await;
        if *warned == month {
            return;
        }
        *warned = month.to_string();
        tracing::warn!(
            month,
            "the month is unmeasurable (an unpriced cloud response or an unreadable spend); cloud calls are refused"
        );
    }
}

#[async_trait]
impl BudgetGate for BudgetGuard {
    /// Whether a cloud call for `role` may go out now. Without the hard cap
    /// nothing is ever refused. With it: an unmeasurable month (an
    /// answered cloud response nothing could price, or a spend that cannot be read)
    /// refuses cloud fail-closed; otherwise spend at or over the cap refuses — at the
    /// lower background threshold for background roles. Local calls never ask.
    async fn cloud_verdict(&self, role: Role) -> Option<BudgetRefusal> {
        if !self.settings.hard_cap {
            return None;
        }
        let now = self.clock.now();
        let month = self.month(now);
        let mut guard = self.spend.lock().await;
        if let Err(error) = self.refresh(&mut guard, now).await {
            self.warn_unmeasurable_once(&month).await;
            tracing::warn!(
                error = %error,
                "the month's spend cannot be read; cloud calls are refused"
            );
            return Some(BudgetRefusal::Unmeasurable);
        }
        let Some(spend) = guard.as_ref() else {
            // refresh() only succeeds with a cached month; defensive.
            self.warn_unmeasurable_once(&month).await;
            return Some(BudgetRefusal::Unmeasurable);
        };
        // Fail-closed: a month with unpriced cloud responses cannot be measured
        // (only answered ones count — a failed attempt is noted for
        // the /status line, it does not make the month unmeasurable).
        if spend.unpriced > 0 {
            self.warn_unmeasurable_once(&month).await;
            return Some(BudgetRefusal::Unmeasurable);
        }
        let threshold = if Self::is_background(role) {
            self.background_threshold_micro()
        } else {
            self.monthly_micro()
        };
        (spend.micro_usd >= threshold).then_some(BudgetRefusal::OverCap)
    }

    /// Whether the monthly budget is enforced: the hard cap is on,
    /// so the router also skips a cloud provider it cannot price before the call.
    fn enforcing(&self) -> bool {
        self.settings.hard_cap
    }

    /// Notes one recorded call: the running total takes what the call cost,
    /// a stale or changed month is refreshed from the store, and the soft warning is
    /// checked once per month. A store failure is logged, never fatal to the call.
    async fn note_call(&self, call: &ModelCall) {
        let now = self.clock.now();
        let mut guard = self.spend.lock().await;
        // The running total takes what this call cost first: the call is already in
        // the store, but the last read predates it, so the add is the call's share
        // until the next refresh replaces the total with the store's. With no cache
        // there is nothing to add to; the read below is the absolute truth.
        // A call whose store write failed (the router's two record
        // attempts both failed) is not in the store — but it is noted here anyway:
        // it still counts until the next refresh replaces the total with the store's
        // truth, which then drops it.
        if let Some(spend) = guard.as_mut() {
            // A call the last read already saw — it started strictly
            // before the refresh — is in the store's total; adding it again would
            // double-count it for up to the cache's five minutes. A refresh between
            // the write and this note (another call's note or a verdict) is exactly
            // that case. A call recorded at or after the read is not in the total
            // yet, so it is added.
            if call.at >= spend.refreshed_at {
                if let Some(usage) = &call.usage
                    && let Cost::MicroUsd(micro) = usage.cost
                {
                    spend.micro_usd = spend.micro_usd.saturating_add(micro);
                }
                // Only an answered call counts towards the unmeasurable month
                // (unpriced *responses*); a call that reached the
                // provider but failed is noted for the /status line, not counted here.
                if call.ok && call.cost_source == Some(CostSource::Unpriced) {
                    spend.unpriced = spend.unpriced.saturating_add(1);
                }
            }
        }
        // A month change or a stale cache: read the store's truth (which now includes
        // this call).
        if let Err(error) = self.refresh(&mut guard, now).await {
            tracing::warn!(
                error = %error,
                "could not read the month's spend; the budget warning waits for the next call"
            );
            return;
        }
        let Some(spend) = guard.as_mut() else {
            return;
        };
        if spend.month != self.month(now) {
            return; // defensive: refresh() normalises the month
        }
        self.check_warning(spend, now).await;
    }
}

/// Whether `error` is the monthly budget refusing a call: job handlers retry
/// it — the capture waits in the queue, it does not fail — and dream modules stop with
/// reason `budget`.
#[must_use]
pub fn is_budget_refusal(error: &EngineError) -> bool {
    matches!(error, EngineError::Model(ModelError::BudgetSpent { .. }))
}

/// Clears the outage-wait keys of `job` from the store: the waits and the first
/// wait time. A store failure is logged, never fatal — the job's outcome stands.
pub async fn clear_outage_keys(store: &Arc<dyn Store>, job: &Job) {
    for key in [
        format!("outage:waits:{}", job.id),
        format!("outage:first_wait:{}", job.id),
    ] {
        if let Err(e) = store.kv_delete(&key).await {
            tracing::warn!(error = %e, key = %key, "could not clear outage wait key");
        }
    }
}

/// The `kv` key the once-a-month warning is marked under.
fn warned_key(month: &str) -> String {
    format!("{WARNED_PREFIX}{month}")
}

/// Micro-USD from a USD amount, rounded up (a fraction of a micro-USD counts,
/// fail-closed — the same rule the prices follow). An amount that is not finite or not
/// positive is zero; one past the u64 top saturates.
fn micro_from_usd(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    let micro = usd * 1_000_000.0;
    if micro >= u64::MAX as f64 {
        return u64::MAX;
    }
    micro.ceil() as u64
}

/// The soft number as the warning shows it: two decimals, trailing zeros and a
/// trailing dot cut — `20.0` reads `$20`, `20.5` reads `$20.5`.
fn trim_usd(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}
