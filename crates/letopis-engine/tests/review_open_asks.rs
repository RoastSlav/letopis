//! The open review questions: what the user's page reads from the attention
//! ledger — unanswered, unexpired Review and Event asks with their items and buttons —
//! newest first, one entry per item, and nothing hidden by age.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::attention::{Ask, AskSurface, NewAsk};
use letopis_core::change::{ItemDraft, ItemRef};
use letopis_core::chat::{ButtonAction, CardAction};
use letopis_core::ids::{AskId, ItemId};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::{AttentionRepo, Clock};
use letopis_engine::attention;
use letopis_engine::review::{self, OpenAsk};
use letopis_testkit::{Hook, HookedStore};
use std::sync::Arc;

/// Records one ask for `item` on `surface` at the clock's time.
async fn ask(tb: &Testbed, surface: AskSurface, item: ItemId) -> Ask {
    attention::record_ask(&tb.deps(), surface, Some(item), None, None)
        .await
        .unwrap()
}

/// Records an ask whose expiry has already passed: the store write takes it, the read
/// leaves it out.
async fn expired_ask(tb: &Testbed, item: ItemId) -> Ask {
    let expired_at = tb.clock.now() - SignedDuration::from_hours(1);
    tb.store
        .record_ask(
            NewAsk {
                surface: AskSurface::Review,
                subject_item: Some(item),
                subject_proposal: None,
                chat_message: None,
                expires_at: Some(expired_at),
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
}

/// The buttons' words, in order.
fn labels(row: &OpenAsk) -> Vec<&str> {
    row.buttons
        .iter()
        .map(|button| button.label.as_str())
        .collect()
}

/// Unanswered Review and Event asks are listed, newest first, with their items, the
/// projects and persons they point at, and their card's buttons.
#[tokio::test]
async fn lists_unanswered_review_and_event_asks_with_their_buttons() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let project = tb.seed(ItemKind::Project, "Home Lab").await;
    let person = tb.seed(ItemKind::Person, "Ivan").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.project = Some(ItemRef::Existing(project));
    draft.person = Some(ItemRef::Existing(person));
    let task = tb.seed_draft(draft).await;
    let review_ask = ask(&tb, AskSurface::Review, task).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let event = tb.seed(ItemKind::Event, "Landlord meeting").await;
    let event_ask = ask(&tb, AskSurface::Event, event).await;

    let open = review::open_asks(&deps).await.unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(open[0].ask.id, event_ask.id, "newest ask first");
    assert_eq!(open[0].item.id, event);
    assert_eq!(labels(&open[0]), vec!["It happened", "Didn't happen"]);
    assert_eq!(open[0].project, None, "an event has no project on the card");
    assert_eq!(open[1].ask.id, review_ask.id);
    assert_eq!(labels(&open[1]), vec!["Done", "Not now", "Not doing it"]);
    assert_eq!(
        open[1]
            .project
            .as_ref()
            .map(|item| item.title.clone())
            .as_deref(),
        Some("Home Lab")
    );
    assert_eq!(
        open[1]
            .person
            .as_ref()
            .map(|item| item.title.clone())
            .as_deref(),
        Some("Ivan")
    );
}

/// An answered ask, an expired one, a closed item's ask and an ask for an item the
/// store does not know are all left out.
#[tokio::test]
async fn answered_expired_closed_and_unknown_item_asks_are_left_out() {
    let tb = Testbed::new();
    let answered = tb.seed(ItemKind::Task, "Answered").await;
    ask(&tb, AskSurface::Review, answered).await;
    attention::record_answer(&tb.deps(), AskSurface::Review, Some(answered), None, "done")
        .await
        .unwrap();
    let expired_item = tb.seed(ItemKind::Task, "Expired").await;
    let _ = expired_ask(&tb, expired_item).await;
    let closed = tb.seed(ItemKind::Task, "Closed").await;
    tb.set_status(closed, ItemStatus::Done).await;
    ask(&tb, AskSurface::Review, closed).await;

    // An ask for an item the store does not know: no store write can produce it, so
    // the wrapper hands it back on the read.
    let store = Arc::new(HookedStore::new(tb.store.clone(), |_| Hook::Pass));
    store.add_ask(Ask {
        id: AskId::new(),
        surface: AskSurface::Review,
        subject_item: Some(ItemId::new()),
        subject_proposal: None,
        chat_message: None,
        asked_at: tb.clock.now(),
        answered_at: None,
        answer: None,
        expires_at: None,
    });
    let mut deps = tb.deps();
    deps.store = store;

    let open = review::open_asks(&deps).await.unwrap();
    assert!(
        open.is_empty(),
        "nothing is left: {:?}",
        open.iter()
            .map(|row| row.item.title.clone())
            .collect::<Vec<_>>()
    );
}

/// Two asks for one item are one entry: the newest ask is the one listed.
#[tokio::test]
async fn one_entry_per_item_newest_ask() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Asked twice").await;
    let first = ask(&tb, AskSurface::Review, item).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let second = ask(&tb, AskSurface::Review, item).await;

    let open = review::open_asks(&deps).await.unwrap();
    assert_eq!(open.len(), 1, "one entry per item");
    assert_eq!(open[0].ask.id, second.id, "the newest ask is the entry");
    assert_ne!(open[0].ask.id, first.id);
}

/// Fade, Wait and Proposal asks are not listed: their follow-ups come as replies.
#[tokio::test]
async fn fade_and_proposal_asks_are_not_listed() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let faded = tb.seed(ItemKind::Task, "Faded").await;
    ask(&tb, AskSurface::Fade, faded).await;
    let waited = tb.seed(ItemKind::Task, "Waited").await;
    ask(&tb, AskSurface::Wait, waited).await;
    let proposal = tb.seed_open_links(1).await.remove(0);
    attention::record_ask(&tb.deps(), AskSurface::Proposal, None, Some(proposal), None)
        .await
        .unwrap();

    let open = review::open_asks(&deps).await.unwrap();
    assert!(
        open.is_empty(),
        "only Review and Event asks are listed: {:?}",
        open.iter()
            .map(|row| row.ask.surface.as_str())
            .collect::<Vec<_>>()
    );
}

/// An unanswered ask is never hidden by its age — 90 days old is still listed.
#[tokio::test]
async fn an_old_unanswered_ask_still_shows() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "An old question").await;
    ask(&tb, AskSurface::Review, item).await;
    tb.clock.advance(SignedDuration::from_hours(24 * 90));

    let open = review::open_asks(&deps).await.unwrap();
    assert_eq!(open.len(), 1, "an old unanswered ask still shows");
    assert_eq!(open[0].item.id, item);
}

/// The event question carries no "Moved" button: it only answers "Tell me the new
/// date.", which needs a typed chat reply the page cannot take.
#[tokio::test]
async fn an_event_question_has_no_moved_button() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let event = tb.seed(ItemKind::Event, "Landlord meeting").await;
    ask(&tb, AskSurface::Event, event).await;

    let open = review::open_asks(&deps).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(labels(&open[0]), vec!["It happened", "Didn't happen"]);
    assert!(
        !open[0].buttons.iter().any(|button| matches!(
            button.action,
            ButtonAction::Card {
                action: CardAction::Moved,
                ..
            }
        )),
        "the Moved button is gone"
    );
}
