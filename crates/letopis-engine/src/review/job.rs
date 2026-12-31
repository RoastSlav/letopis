//! The evening review job: tonight's cards as one message to the user's
//! channel, one row of buttons per card; the cards are marked shown and
//! recorded on the attention ledger — every card that goes out is an ask, all
//! with the message's id, answered when its button is pressed.

use super::message::one_message;
use super::{cards_to_send, pick};
use crate::attention;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::home::send_home;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::chat::Outbound;
use letopis_core::job::Job;

/// Sends the evening review: the job handler the hub registers for `evening_review`.
pub struct EveningReview {
    deps: Deps,
}

impl EveningReview {
    /// An evening-review service over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Tonight's cards as one message to the user's channel, marks them
    /// shown and records them on the attention ledger — each card that goes out
    /// is an ask, answered when the button is pressed. Returns how many went out. Fewer
    /// than [`MIN_CARDS`](super::MIN_CARDS) review cards — or no home channel — means no review cards go
    /// out (quiet evenings are fine); past-event cards may still go out alone, but
    /// never pull 1-2 review cards out under the minimum. A chat send
    /// failure is logged, not fatal; the cards are still in the vault and search. Once any
    /// card went out, a `mark_shown` failure is logged and the run completes: a retry would
    /// send every card again, and the worst a forgotten show costs is one item asked about
    /// again tomorrow.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure while reading (picking the cards).
    pub async fn send(&self, now: Timestamp) -> Result<usize, EngineError> {
        let cards = pick(&self.deps, now).await?;
        if cards.is_empty() {
            return Ok(0);
        }
        let to_send = cards_to_send(cards);
        if to_send.is_empty() {
            return Ok(0);
        }
        if self.deps.home.is_empty() {
            tracing::warn!("no home channel; the evening review has nowhere to go");
            return Ok(0);
        }
        let message = one_message(&to_send);
        let mut shown = Vec::new();
        let sent = send_home(&*self.deps.chat, &self.deps.home, |home| {
            let mut out = Outbound::text(home.clone(), message.text.clone());
            out.buttons = message.buttons.clone();
            out.button_rows = message.rows.clone();
            out
        })
        .await;
        match sent {
            Ok(target) => {
                for card in &to_send {
                    shown.push(card.item);
                    // The card went out: it is an ask on the ledger, all of
                    // them with the one message's id. A ledger write that fails is
                    // logged, not fatal — the card is out either way, and a retry
                    // would send the message again.
                    if let Err(e) = attention::record_ask(
                        &self.deps,
                        card.surface,
                        Some(card.item),
                        None,
                        Some(target.clone()),
                    )
                    .await
                    {
                        tracing::error!(
                            error = %e, item = %card.item,
                            "could not record the review ask on the ledger"
                        );
                    }
                }
            }
            Err(e) => tracing::error!(
                error = %e, cards = to_send.len(),
                "could not send the evening review"
            ),
        }
        if !shown.is_empty()
            && let Err(e) = self.deps.store.mark_shown(&shown, now).await
        {
            tracing::error!(
                error = %e, items = shown.len(),
                "could not mark the review cards shown; the job completes anyway"
            );
        }
        Ok(shown.len())
    }
}

#[async_trait]
impl JobHandler for EveningReview {
    /// Runs the `evening_review` job: tonight's cards, once a day. The scheduler enqueues
    /// `evening_review:<date>` with that unique key and skips a key the queue has seen in
    /// any state, so only one job per day exists. A run that could not read the
    /// store is a [`JobFailure::Retry`]; a run that sent (or found nothing) completes.
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        let now = self.deps.clock.now();
        match self.send(now).await {
            Ok(_) => Ok(()),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }
}
