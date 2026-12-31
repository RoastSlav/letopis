//! The review questions the user's inbox answers (for the page in):
//! the open asks of the attention ledger with their items, the projects and
//! persons they point at, and the buttons their cards carry.
//!
//! Read-only: nothing here decides, answers or writes. The state lives in the store, so
//! a question answered on Discord says "already decided" here and the other way round.
//! Nothing is hidden by age: an unanswered ask waits for the user however
//! long it has been open.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::review::cards;
use jiff::Timestamp;
use letopis_core::attention::{Ask, AskSurface};
use letopis_core::chat::{Button, ButtonAction, CardAction};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use std::collections::BTreeMap;

/// How many open questions the inbox lists at once, newest first.
pub const OPEN_ASK_LIMIT: usize = 50;

/// One open question: the ask as the ledger holds it, the item it is about, the
/// projects and persons the item points at, and the buttons its card carries.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAsk {
    /// The ask as the ledger holds it.
    pub ask: Ask,
    /// The item the question is about.
    pub item: Item,
    /// The item's project, when it points at one the store knows.
    pub project: Option<Item>,
    /// The item's person, when it points at one the store knows.
    pub person: Option<Item>,
    /// The buttons: the review card's three, the event card's two (no "Moved").
    pub buttons: Vec<Button>,
}

/// The open questions of the attention ledger: every unanswered, unexpired ask of the
/// [`AskSurface::Review`] and [`AskSurface::Event`] surfaces whose item is known and
/// live, newest ask first, one entry per item (the newest ask for it), at most
/// [`OPEN_ASK_LIMIT`].
///
/// A `Fade`, `Wait` or `Proposal` ask is not listed — its follow-up comes as a reply to
/// the card, not as a question of its own. An item that is closed, removed or gone is
/// left out: the press on it answers "That one is already taken care of."
///
/// The filter is shared with the inbox's count ([`listable_asks`]); this builds the
/// rows — the buttons, the projects and persons — from what the filter lists.
///
/// # Errors
///
/// [`EngineError::Store`] when the ledger or the item reads fail.
pub async fn open_asks(deps: &Deps) -> Result<Vec<OpenAsk>, EngineError> {
    let listed = listable_asks(deps).await?;
    // One read for the projects and persons the listed items point at.
    let linked_ids: Vec<ItemId> = listed
        .iter()
        .flat_map(|(_, item)| [item.project, item.person].into_iter().flatten())
        .collect();
    let linked = deps.store.items_by_id(&linked_ids).await?;
    let linked_by_id: BTreeMap<ItemId, &Item> = linked.iter().map(|item| (item.id, item)).collect();
    let mut out: Vec<OpenAsk> = Vec::with_capacity(listed.len());
    for (ask, item) in listed {
        let buttons = match ask.surface {
            AskSurface::Review => cards::buttons(item.id),
            AskSurface::Event => without_moved(cards::event_buttons(item.id)),
            _ => continue, // filtered above: a defensive match, never reached
        };
        out.push(OpenAsk {
            project: item
                .project
                .and_then(|project| linked_by_id.get(&project).copied().cloned()),
            person: item
                .person
                .and_then(|person| linked_by_id.get(&person).copied().cloned()),
            buttons,
            item,
            ask,
        });
    }
    Ok(out)
}

/// The asks the inbox lists, in the order and at the count [`open_asks`] shows: the
/// filter the two share — every unanswered, unexpired [`AskSurface::Review`]
/// and [`AskSurface::Event`] ask whose item is known and live, newest ask first, one
/// per item, cut to [`OPEN_ASK_LIMIT`] — each with its item, and nothing else: one
/// `items_by_id` read, no projects and no persons. The count reads only this
/// ([`crate::proposals::inbox_count`]); the rows build from it on top.
///
/// # Errors
///
/// [`EngineError::Store`] when the ledger or the item reads fail.
pub(crate) async fn listable_asks(deps: &Deps) -> Result<Vec<(Ask, Item)>, EngineError> {
    let now = deps.clock.now();
    let mut asks = deps.store.asks_since(Timestamp::UNIX_EPOCH).await?;
    asks.sort_by_key(|ask| ask.asked_at);
    // Newest ask first, one entry per item: the newest ask for an item is the one the
    // owner has not answered yet.
    let mut picks: Vec<(Ask, ItemId)> = Vec::new();
    for ask in asks.into_iter().rev() {
        if ask.answered_at.is_some() || expired(&ask, now) {
            continue;
        }
        if !matches!(ask.surface, AskSurface::Review | AskSurface::Event) {
            continue;
        }
        let Some(item) = ask.subject_item else {
            continue;
        };
        if picks.iter().any(|(_, seen)| *seen == item) {
            continue;
        }
        picks.push((ask, item));
    }
    let ids: Vec<ItemId> = picks.iter().map(|(_, item)| *item).collect();
    let found = deps.store.items_by_id(&ids).await?;
    let by_id: BTreeMap<ItemId, &Item> = found.iter().map(|item| (item.id, item)).collect();
    let mut out: Vec<(Ask, Item)> = Vec::new();
    for (ask, id) in picks {
        let Some(item) = by_id.get(&id).copied() else {
            continue; // the store no longer knows the item
        };
        if !item.status.is_live() {
            continue;
        }
        out.push((ask, item.clone()));
    }
    out.truncate(OPEN_ASK_LIMIT);
    Ok(out)
}

/// Whether the ask's expiry has passed: an ask with no `expires_at` never does.
fn expired(ask: &Ask, now: Timestamp) -> bool {
    ask.expires_at.is_some_and(|at| at <= now)
}

/// The event question's buttons without "Moved": that button only answers "Tell me the
/// new date.", which needs a typed chat reply the page cannot take — the page links the
/// item's edit form instead. An enum match, not a word list.
fn without_moved(buttons: Vec<Button>) -> Vec<Button> {
    buttons
        .into_iter()
        .filter(|button| {
            !matches!(
                button.action,
                ButtonAction::Card {
                    action: CardAction::Moved,
                    ..
                }
            )
        })
        .collect()
}
