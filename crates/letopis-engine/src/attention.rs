//! The attention ledger: one record of everything Bayun asked the user, with
//! one daily budget over it. Every card with answer buttons is recorded when it is sent
//! and answered when the button is pressed; receipts and their Undo are not asks. The
//! surfaces read the ledger for the day's room ([`review_room`], [`proposal_room`]) and
//! the evening review reads it for what was asked recently ([`recently_asked`]).
//!
//! The budget defaults — 8 asking cards a local day across all surfaces, proposals at
//! most 3 of them, review at most 5 — are `[attention]` in the config; the engine cannot
//! depend on `letopis-config`, so the hub copies the plain numbers into
//! [`Deps::attention`](crate::deps::Deps).

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp, civil::Time};
use letopis_core::attention::{Ask, AskSurface, NewAsk};
use letopis_core::chat::MessageRef;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::job::JobKind;

/// The daily asking budget: at most [`daily_total`](Self::daily_total) cards with answer
/// buttons a local day across all surfaces — proposals at most
/// [`proposal_max`](Self::proposal_max) of them, review at most [`review_max`](Self::review_max).
/// The defaults are `[attention]` in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionSettings {
    /// At most this many asking cards per local day, across all surfaces.
    pub daily_total: usize,
    /// At most this many of them are proposal cards.
    pub proposal_max: usize,
    /// At most this many of them are review cards.
    pub review_max: usize,
}

impl Default for AttentionSettings {
    /// The defaults: 8 a day, proposals at most 3, review at most 5.
    fn default() -> Self {
        Self {
            daily_total: 8,
            proposal_max: 3,
            review_max: 5,
        }
    }
}

/// How far back [`record_answer`] looks for the open ask a button press belongs to:
/// the review's own windows are 3 and 7 days, so an ask older than this is outside every
/// rule that reads it.
const LOOKUP_DAYS: u32 = 30;

/// Records one ask: a card with answer buttons went out. Returns the recorded ask.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn record_ask(
    deps: &Deps,
    surface: AskSurface,
    subject_item: Option<ItemId>,
    subject_proposal: Option<ProposalId>,
    chat_message: Option<MessageRef>,
) -> Result<Ask, EngineError> {
    let ask = NewAsk {
        surface,
        subject_item,
        subject_proposal,
        chat_message,
        expires_at: None,
    };
    Ok(deps.store.record_ask(ask, deps.clock.now()).await?)
}

/// The newest unanswered ask for one subject on one surface, within the lookup window
/// ([`LOOKUP_DAYS`]). `None` when there is no open ask.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn open_ask(
    deps: &Deps,
    surface: AskSurface,
    item: Option<ItemId>,
    proposal: Option<ProposalId>,
) -> Result<Option<Ask>, EngineError> {
    let now = deps.clock.now();
    let since = now
        .saturating_sub(SignedDuration::from_hours(24 * i64::from(LOOKUP_DAYS)))
        .unwrap_or(now);
    Ok(deps
        .store
        .asks_since(since)
        .await?
        .into_iter()
        .filter(|ask| {
            ask.surface == surface
                && ask.subject_item == item
                && ask.subject_proposal == proposal
                && ask.answered_at.is_none()
        })
        .max_by_key(|ask| ask.asked_at))
}

/// Records the answer to a card button press: the newest unanswered ask for the subject
/// is stamped with `answer` at the clock's time. No open ask — a press on a card the
/// ledger never saw, or a second press — records nothing and is not an error.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn record_answer(
    deps: &Deps,
    surface: AskSurface,
    item: Option<ItemId>,
    proposal: Option<ProposalId>,
    answer: &str,
) -> Result<(), EngineError> {
    let now = deps.clock.now();
    match open_ask(deps, surface, item, proposal).await? {
        Some(ask) => {
            deps.store.record_answer(ask.id, answer, now).await?;
            Ok(())
        }
        None => {
            tracing::debug!(
                surface = surface.as_str(),
                "a card press with no open ask on the ledger; nothing recorded"
            );
            Ok(())
        }
    }
}

/// Stamps the open ask the card button was pressed on: the unanswered ask of `item` that
/// went out as the chat message `message` — its channel and id (one
/// message carries an ask per card, and the same item may sit in an older message on
/// another platform too). Returns whether there was one; `false` means the caller falls
/// back to the newest open ask for the subject.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn answer_on_message(
    deps: &Deps,
    message: &MessageRef,
    item: ItemId,
    answer: &str,
) -> Result<bool, EngineError> {
    let now = deps.clock.now();
    let ask = deps
        .store
        .asks_for_message(message)
        .await?
        .into_iter()
        .find(|ask| ask.subject_item == Some(item) && ask.answered_at.is_none());
    match ask {
        Some(ask) => {
            deps.store.record_answer(ask.id, answer, now).await?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// The asks about one subject in the last `days` days, oldest first.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn recently_asked(
    deps: &Deps,
    item: Option<ItemId>,
    proposal: Option<ProposalId>,
    days: u32,
) -> Result<Vec<Ask>, EngineError> {
    let now = deps.clock.now();
    let since = now
        .saturating_sub(SignedDuration::from_hours(24 * i64::from(days)))
        .unwrap_or(now);
    Ok(deps
        .store
        .asks_since(since)
        .await?
        .into_iter()
        .filter(|ask| ask.subject_item == item && ask.subject_proposal == proposal)
        .collect())
}

/// How many asks today — the local day in the user's time zone — came from the given
/// surfaces.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn asks_today(deps: &Deps, surfaces: &[AskSurface]) -> Result<usize, EngineError> {
    let now = deps.clock.now();
    let day_start = day_start(deps, now);
    Ok(deps
        .store
        .asks_since(day_start)
        .await?
        .into_iter()
        .filter(|ask| surfaces.contains(&ask.surface))
        .count())
}

/// How many review cards the day's budget still leaves: at most
/// [`review_max`](AttentionSettings::review_max), and never more than what is left of
/// [`daily_total`](AttentionSettings::daily_total) after every surface's asks today.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn review_room(deps: &Deps) -> Result<usize, EngineError> {
    let settings = deps.attention;
    let used = asks_today(deps, &AskSurface::ALL).await?;
    Ok(settings
        .review_max
        .min(settings.daily_total.saturating_sub(used)))
}

/// How many proposal cards the day's budget still leaves: at most
/// [`proposal_max`](AttentionSettings::proposal_max) minus today's proposal asks and
/// today's queued, not yet sent card jobs — the room a queued card holds until the
/// ask lands on the ledger when it sends — and never more than what is
/// left of [`daily_total`](AttentionSettings::daily_total) after every surface's asks
/// today.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn proposal_room(deps: &Deps) -> Result<usize, EngineError> {
    let settings = deps.attention;
    let proposals = asks_today(deps, std::slice::from_ref(&AskSurface::Proposal)).await?;
    let used = asks_today(deps, &AskSurface::ALL).await?;
    // The cards queued today that have not gone out yet hold their room: the ask
    // lands on the ledger when the card sends, so without this count a trigger that
    // runs before the card jobs would queue the day's cards twice over.
    let queued = deps
        .store
        .queued_since(
            &[JobKind::proposal_card()],
            day_start(deps, deps.clock.now()),
        )
        .await?;
    Ok(settings
        .proposal_max
        .saturating_sub(proposals)
        .saturating_sub(queued as usize)
        .min(settings.daily_total.saturating_sub(used)))
}

/// The first instant of the local day `now` falls in: midnight in the user's time
/// zone. A midnight that does not exist (a DST edge) falls back to `now` — the whole
/// elapsed day then counts as today, which only spends budget early.
fn day_start(deps: &Deps, now: Timestamp) -> Timestamp {
    let zone = deps.clock.time_zone();
    let today = now.to_zoned_datetime(zone.clone()).date();
    zone.to_timestamp(Time::midnight().to_datetime(today))
        .unwrap_or(now)
}
