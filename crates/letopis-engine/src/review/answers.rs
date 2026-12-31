//! How a card button press answers the attention ledger: the ask of the
//! pressed message first, else the newest open ask for the item.

use crate::attention;
use crate::deps::Deps;
use letopis_core::attention::AskSurface;
use letopis_core::chat::{CardAction, MessageRef};
use letopis_core::item::Item;

/// Answers the ask of `item` on the pressed `message`, when there is one open. Returns
/// whether it did; a ledger failure is logged and counts as not answered.
async fn answer_on_pressed_message(
    deps: &Deps,
    item: &Item,
    message: Option<&MessageRef>,
    answer: &str,
) -> bool {
    let Some(message) = message else {
        return false;
    };
    match attention::answer_on_message(deps, message, item.id, answer).await {
        Ok(answered) => answered,
        Err(e) => {
            tracing::error!(
                error = %e, item = %item.id,
                "could not answer the ask of the pressed message on the ledger"
            );
            false
        }
    }
}

/// The answer a press on an item that is already closed records on its open ask.
pub(crate) const CLOSED_ANSWER: &str = "closed";

/// Closes the open review and event asks of an item that was closed elsewhere. A ledger
/// failure is logged, never fails the button.
pub(super) async fn close_open_asks(deps: &Deps, item: &Item, message: Option<&MessageRef>) {
    if answer_on_pressed_message(deps, item, message, CLOSED_ANSWER).await {
        return;
    }
    for surface in [AskSurface::Review, AskSurface::Event] {
        if let Err(e) =
            attention::record_answer(deps, surface, Some(item.id), None, CLOSED_ANSWER).await
        {
            tracing::error!(
                error = %e, item = %item.id,
                "could not close the ask of a closed item on the ledger"
            );
        }
    }
}

/// Which surface the press answers, and whether it answers anything at all. The review card's actions answer the `Review` ask; the follow-up
/// question's Someday and the confirmed drop answer the `Fade` ask; Drop answers
/// whichever is open. A ledger failure is logged, never fails the button.
pub(super) async fn record_press_answer(
    deps: &Deps,
    item: &Item,
    action: CardAction,
    message: Option<&MessageRef>,
) {
    let on_card = matches!(
        action,
        CardAction::Done
            | CardAction::NotNow
            | CardAction::Drop
            | CardAction::Happened
            | CardAction::DidNotHappen
            | CardAction::Moved
    );
    if on_card && answer_on_pressed_message(deps, item, message, action.as_str()).await {
        return;
    }
    let surface = match action {
        CardAction::Someday | CardAction::DropConfirmed => Some(AskSurface::Fade),
        CardAction::Drop => {
            match attention::open_ask(deps, AskSurface::Fade, Some(item.id), None).await {
                Ok(Some(_)) => Some(AskSurface::Fade),
                _ => Some(AskSurface::Review),
            }
        }
        CardAction::Done | CardAction::NotNow => Some(AskSurface::Review),
        // Past-event card: the answer belongs to the Event ask.
        CardAction::Happened | CardAction::DidNotHappen | CardAction::Moved => {
            Some(AskSurface::Event)
        }
        // Wake and Background are the nudge receipt's buttons, not the review's:
        // receipts are not asks, and the press must not stamp an open review ask.
        CardAction::Wake | CardAction::Background => None,
    };
    let Some(surface) = surface else {
        return;
    };
    if let Err(e) =
        attention::record_answer(deps, surface, Some(item.id), None, action.as_str()).await
    {
        tracing::error!(
            error = %e, item = %item.id,
            "could not record the card answer on the ledger"
        );
    }
}
