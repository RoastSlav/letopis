//! The evening review as one message: a title, a numbered
//! entry per card — bold title and kind, then a small line of why — and a row of three
//! numbered buttons per card. A button press answers its row: [`render_message`] builds
//! the message again from the ledger, the answered entries showing the answer in place of
//! the why and losing their row, the others staying as they were.

use super::answers::CLOSED_ANSWER;
use super::cards::{
    DETAIL_CAP, TITLE_CAP, WHY_CAP, buttons, event_buttons, event_reason, heading, why,
};
use super::{Card, FOCUS_DAYS, FOLLOW_UP_MAX_DAYS, MAX_CARDS};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::focus::{FocusSignal, rank, waiting_met};
use crate::layout::small;
use jiff::Timestamp;
use letopis_core::attention::{Ask, AskSurface};
use letopis_core::chat::{Button, CardAction, MessageRef};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use std::collections::BTreeMap;

/// The one evening message: its text, its buttons and the length of each button row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewMessage {
    /// The message text: the title, then a numbered entry per card.
    pub text: String,
    /// Every unanswered card's buttons, in card order, labels led by the card's number.
    pub buttons: Vec<Button>,
    /// The length of each button row: one row per card that still has buttons. Empty
    /// when the message uses the plain layout.
    pub rows: Vec<usize>,
}

/// The small line of an entry whose item was closed by another path.
const CLOSED_STATUS: &str = "already taken care of";

/// The heading of the one evening message.
const MESSAGE_TITLE: &str = "**Tonight's check-in**";

/// The most characters the message may have: the chat adapter splits a message at 1900
/// characters and the buttons go on the last part, so a longer review would move them
/// away from their entries.
pub(crate) const MESSAGE_BUDGET: usize = 1900;

/// The most characters one entry can have, by the caps alone: `"N. "`, the bold title
/// (each character may be escaped to two, plus the four `*`), `" — "`, the details, a
/// line break, `"-# "` and the why line.
const ENTRY_MAX: usize = 3 + (2 * TITLE_CAP + 4) + 3 + DETAIL_CAP + 1 + 3 + WHY_CAP;

/// The title line and the blank lines between the entries.
const OVERHEAD: usize = MESSAGE_TITLE.len() + 2 + 2 * MAX_CARDS;

// The bound by construction: the longest review the caps allow fits the budget.
const _: () = assert!(MAX_CARDS * ENTRY_MAX + OVERHEAD <= MESSAGE_BUDGET);

/// One numbered entry: `N. **Title** — kind · Project`, then its small line, cut to
/// [`WHY_CAP`] characters.
fn entry(number: usize, heading: &str, line: &str) -> String {
    format!(
        "{number}. {heading}\n{}",
        small(&crate::text::cut(line, WHY_CAP))
    )
}

/// `buttons` with each label led by the card's number: `2 · Not now`.
fn numbered(number: usize, buttons: &[Button]) -> Vec<Button> {
    buttons
        .iter()
        .map(|button| Button {
            label: format!("{number} · {}", button.label),
            action: button.action,
        })
        .collect()
}

/// The cards as one message: the title, a numbered entry per card with its why as a small
/// line, and every card's buttons numbered to match, one row per card. A lone card goes
/// out as it always did — plain text and unnumbered buttons — since a press on a message
/// with one ask is handled as before.
pub(crate) fn one_message(cards: &[Card]) -> ReviewMessage {
    if let [card] = cards {
        return ReviewMessage {
            text: card.text.clone(),
            buttons: card.buttons.clone(),
            rows: Vec::new(),
        };
    }
    let entries: Vec<String> = cards
        .iter()
        .enumerate()
        .map(|(i, card)| entry(i + 1, &card.heading, &card.why))
        .collect();
    ReviewMessage {
        text: format!("{MESSAGE_TITLE}\n\n{}", entries.join("\n\n")),
        buttons: cards
            .iter()
            .enumerate()
            .flat_map(|(i, card)| numbered(i + 1, &card.buttons))
            .collect(),
        rows: cards.iter().map(|card| card.buttons.len()).collect(),
    }
}

/// The review message `message` as it stands now, built from its asks on the ledger:
/// each answered entry keeps its title and shows its answer (`✓ done`, `later`, `✗ not
/// doing it`, `happened`, `didn't happen`, `moved`) in place of the why, and loses its
/// row of buttons; the unanswered entries stay as they were, with the same numbers.
///
/// `None` when the message has fewer than two asks on the ledger: a card sent before the
/// review was one message, a lone card, or a message that is not a review at all. The
/// caller then handles the press as it always did.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn render_message(
    deps: &Deps,
    message: &MessageRef,
) -> Result<Option<ReviewMessage>, EngineError> {
    let asks = deps.store.asks_for_message(message).await?;
    if asks.len() < 2 {
        return Ok(None);
    }
    let ids: Vec<ItemId> = asks.iter().filter_map(|ask| ask.subject_item).collect();
    let items = deps.store.items_by_id(&ids).await?;
    let linked: Vec<ItemId> = items
        .iter()
        .flat_map(|item| item.project.into_iter().chain(item.person))
        .collect();
    let titles: BTreeMap<ItemId, String> = deps
        .store
        .items_by_id(&linked)
        .await?
        .into_iter()
        .map(|item| (item.id, item.title))
        .collect();
    let mut entries = Vec::new();
    let mut all_buttons = Vec::new();
    let mut rows = Vec::new();
    for (i, ask) in asks.iter().enumerate() {
        let number = i + 1;
        let item = ask
            .subject_item
            .and_then(|id| items.iter().find(|item| item.id == id));
        let Some(item) = item else {
            entries.push(entry(number, "(gone)", &status(ask)));
            continue;
        };
        let event = ask.surface == AskSurface::Event;
        let head = heading(item, &titles, event);
        if ask.answered_at.is_some() {
            entries.push(entry(number, &head, &status(ask)));
            continue;
        }
        // Closed elsewhere: nothing left to ask, so the row loses its buttons.
        if !item.status.is_live() {
            entries.push(entry(number, &head, CLOSED_STATUS));
            continue;
        }
        let line = if event {
            event_reason(item)
        } else {
            review_why(deps, item, ask.asked_at).await?
        };
        entries.push(entry(number, &head, &line));
        let row = if event {
            event_buttons(item.id)
        } else {
            buttons(item.id)
        };
        rows.push(row.len());
        all_buttons.extend(numbered(number, &row));
    }
    Ok(Some(ReviewMessage {
        text: format!("{MESSAGE_TITLE}\n\n{}", entries.join("\n\n")),
        buttons: all_buttons,
        rows,
    }))
}

/// The why line of a review card still waiting for its answer, worked out again as it
/// stood when the card went out: the focus and the day are `asked_at`'s.
async fn review_why(deps: &Deps, item: &Item, asked_at: Timestamp) -> Result<String, EngineError> {
    let today = asked_at.to_zoned_datetime(deps.clock.time_zone()).date();
    let waiting = waiting_met(deps, asked_at, FOCUS_DAYS).await?;
    let focus = FocusSignal::recent(deps, asked_at, FOLLOW_UP_MAX_DAYS.unsigned_abs() + 1).await?;
    Ok(rank(vec![item.clone()], &focus, today, &waiting)
        .first()
        .map_or_else(|| "it is still open".to_string(), |r| why(r, today)))
}

/// The small line of an answered entry: the answer in plain words.
fn status(ask: &Ask) -> String {
    match ask.answer.as_deref() {
        Some(a) if a == CardAction::Done.as_str() => "✓ done".to_string(),
        Some(a) if a == CardAction::NotNow.as_str() => "later".to_string(),
        Some(a) if a == CardAction::Drop.as_str() => "✗ not doing it".to_string(),
        Some(a) if a == CardAction::Happened.as_str() => "happened".to_string(),
        Some(a) if a == CardAction::DidNotHappen.as_str() => "didn't happen".to_string(),
        Some(a) if a == CardAction::Moved.as_str() => "moved".to_string(),
        Some(a) if a == CLOSED_ANSWER => CLOSED_STATUS.to_string(),
        Some(other) => other.to_string(),
        None => "answered".to_string(),
    }
}
