//! The proposal job handlers: the `proposals` job the dream night
//! queues and the `proposal_card` jobs the morning flow and that job queue. The card
//! rendering and the queueing live in [`offers`]; the handlers live here.

use crate::attention;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::home::send_home;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::chat::Outbound;
use letopis_core::ids::ProposalId;
use letopis_core::job::Job;
use std::str::FromStr;

/// How long the proposals job waits for the morning message: the cards
/// must not arrive before it. The wait burns no attempt — the job comes back until the
/// message went out or waiting stops making sense ([`MORNING_DUE_WINDOW`]).
const MORNING_WAIT: SignedDuration = SignedDuration::from_mins(5);
/// The due window of a daily job: a job runs
/// from its time until six hours later. The hub's scheduler owns this window — it is
/// exported from the engine so the scheduler and the proposals job that waits for the
/// morning message cannot drift apart. Once the morning job's window has passed
/// without the message going out, it never will for that day, and the proposals job
/// queues the cards instead of waiting forever.
pub const MORNING_DUE_WINDOW: SignedDuration = SignedDuration::from_hours(6);

/// Sends the open proposal cards' jobs: the job handler the hub registers for
/// `proposals`. It queues the cards as `proposal_card` jobs (the morning
/// job queues the same ones, and the unique keys keep them from doubling); the cards
/// themselves go out through [`ProposalCardJob`].
pub struct Proposals {
    deps: Deps,
}

impl Proposals {
    /// A proposals service over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Queues the day's cards; a store failure is a [`JobFailure::Retry`].
    async fn queue_cards(&self) -> Result<(), JobFailure> {
        match super::enqueue_cards(&self.deps).await {
            Ok(_) => Ok(()),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }

    /// Whether waiting for the morning message still makes sense: the job's date is
    /// not before today, a morning time is configured, and the
    /// hub's due window for that date has not passed — past it the scheduler will not
    /// enqueue the day's morning job again, and a hub that missed the whole window
    /// will not run it. With no morning time configured the dream night runs this job
    /// right away: there is no message to wait for.
    fn wait_due(&self, date: Date, today: Date, now: Timestamp) -> bool {
        if date < today {
            return false;
        }
        let Some(at) = self.deps.morning_at else {
            return false;
        };
        let Ok(run_at) = self
            .deps
            .clock
            .time_zone()
            .to_timestamp(at.to_datetime(date))
        else {
            // The morning time cannot be expressed on that date (a DST edge): no
            // message to wait for.
            return false;
        };
        // The window is open until run_at + MORNING_DUE_WINDOW; once it closes, the
        // day's morning job will never run.
        match now.checked_sub(MORNING_DUE_WINDOW) {
            Ok(window_open) => run_at > window_open,
            Err(_) => false,
        }
    }
}

#[async_trait]
impl JobHandler for Proposals {
    /// Runs the `proposals` job: queues the open proposal cards for the day. The day
    /// comes from the job's `proposals:<date>` key — the night that queued the job
    /// named it — falling back to the clock.
    ///
    /// The cards must not arrive before the morning message: the job's
    /// run time is exactly the morning time, and the morning job may not have run
    /// yet. The job waits until the morning job has **run** for the day —
    /// `morning:ran:<date>`, which [`Morning`](crate::morning::Morning) records
    /// whether or not it sent anything — so a quiet morning does not hold the cards
    /// back.
    ///
    /// The wait is bounded: a missed morning must not hold the cards
    /// forever. Once the job's date is before today, once the morning time plus the
    /// hub's due window has passed on that date, or when no morning time is configured
    /// at all, the job queues the cards instead of waiting. A run that could not read
    /// the store is a [`JobFailure::Retry`]; a run that queued (or found nothing)
    /// completes.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let now = self.deps.clock.now();
        let today = now.to_zoned_datetime(self.deps.clock.time_zone()).date();
        let date = crate::worker::key_date(job, "proposals:").unwrap_or(today);
        // The nightly step: expire old undecided proposals and mark gone-evidence ones stale.
        if let Err(e) = super::offers::sweep_stale_proposals(&self.deps).await {
            return Err(JobFailure::Retry(e.to_string()));
        }
        // The morning job ran: queue the cards (even if it sent nothing).
        let ran_key = format!("{}{date}", crate::morning::RAN_PREFIX);
        match self.deps.store.kv_get(&ran_key).await {
            Ok(Some(_)) => return self.queue_cards().await,
            Ok(None) => {}
            // A store that will not answer: a retry, not a wait — the queue itself is
            // the thing that is down.
            Err(e) => {
                tracing::warn!(
                    error = %e, ran_key,
                    "could not check the morning run record; the proposal cards retry"
                );
                return Err(JobFailure::Retry(e.to_string()));
            }
        }
        // Not run yet: wait only while waiting still makes sense.
        if !self.wait_due(date, today, now) {
            tracing::debug!(
                date = %date,
                "the morning message will not come; the proposal cards go out"
            );
            return self.queue_cards().await;
        }
        let wait_until = now.checked_add(MORNING_WAIT).unwrap_or(now);
        tracing::debug!(
            ran_key, wait_until = %wait_until,
            "the morning job has not run; the proposal cards wait"
        );
        Err(JobFailure::Wait(wait_until))
    }
}

/// Sends one proposal card: the job handler the hub registers for `proposal_card`.
/// One card per job, so a failed card retries alone — the morning message
/// and the other cards are never resent. The proposal is re-read and
/// re-checked here: decided in the meantime, or its evidence gone since the queueing,
/// the card does not go out and the job completes quietly.
pub struct ProposalCardJob {
    deps: Deps,
}

impl ProposalCardJob {
    /// A card sender over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Sends the card of `id` to the home channel. A gone or already-decided proposal,
    /// or evidence that all went away, is logged and completes — the user decides a
    /// card that still stands. A chat failure comes back as [`EngineError::Chat`]:
    /// the job retries it, and only this card.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read fails; [`EngineError::Chat`] when the
    /// send failed.
    async fn send_card(&self, id: ProposalId) -> Result<(), EngineError> {
        let Some(proposal) = self.deps.store.get_proposal(id).await? else {
            tracing::warn!(proposal = %id, "a proposal card job for a proposal that is gone");
            return Ok(());
        };
        if !proposal.is_decidable_at(self.deps.clock.now()) {
            tracing::info!(
                proposal = %id,
                "the proposal was decided in the meantime; the card does not go out"
            );
            return Ok(());
        }
        // The evidence can go between the queueing and the send.
        if super::offers::offerable(&self.deps, std::slice::from_ref(&proposal))
            .await?
            .is_empty()
        {
            tracing::info!(
                proposal = %id,
                "the proposal's evidence is all gone; the card does not go out"
            );
            return Ok(());
        }
        if self.deps.home.is_empty() {
            tracing::warn!("no home channel; the proposal card has nowhere to go");
            return Ok(());
        }
        // The card's own rendering: the summary plus the evidence titles and the
        // three decision buttons, exactly as `send_cards` builds them.
        let cards = super::cards(&self.deps, &[proposal]).await?;
        let Some(card) = cards.into_iter().next() else {
            // Defensive: one proposal renders one card.
            return Ok(());
        };
        let target = send_home(&*self.deps.chat, &self.deps.home, |home| {
            let mut out = Outbound::text(home.clone(), card.text.clone());
            out.buttons = card.buttons.clone();
            out
        })
        .await
        .map_err(EngineError::Chat)?;
        // The card went out: it is an ask on the ledger, answered when the
        // button is pressed. A ledger write that fails is logged, not fatal — the
        // card is out either way, and a retry would send it twice.
        if let Err(e) = attention::record_ask(
            &self.deps,
            AskSurface::Proposal,
            None,
            Some(id),
            Some(target),
        )
        .await
        {
            tracing::error!(
                error = %e, proposal = %id,
                "could not record the proposal ask on the ledger"
            );
        }
        Ok(())
    }
}

#[async_trait]
impl JobHandler for ProposalCardJob {
    /// Runs one `proposal_card` job: the payload's proposal, re-checked and sent. A
    /// payload without a usable id is a bug — given up. Anything else that failed
    /// (a store or chat outage) is a [`JobFailure::Retry`]: the card comes back on
    /// its own, the morning message does not.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let Some(id) = job
            .payload
            .get("proposal")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| ProposalId::from_str(raw).ok())
        else {
            return Err(JobFailure::GiveUp(
                "a proposal card job without a proposal id".to_string(),
            ));
        };
        match self.send_card(id).await {
            Ok(()) => Ok(()),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }
}
