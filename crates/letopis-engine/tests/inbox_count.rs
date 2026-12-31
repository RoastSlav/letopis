//! The inbox count: one number for the menu — the open proposals up to
//! [`INBOX_LIMIT`] plus the open asks the inbox lists, the same reads the page's
//! two lists make. Deferred, expired, answered and closed-item asks, two asks for
//! one item and a backlog over the limit all count exactly what the inbox lists.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::attention::{AskSurface, NewAsk};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::{AttentionRepo, Clock};
use letopis_core::proposal::ProposalDecision;
use letopis_engine::attention;
use letopis_engine::proposals::{self, INBOX_LIMIT};
use letopis_engine::review;

/// An ask on the ledger for `item` on `surface` whose expiry has already passed:
/// the store write takes it, the read leaves it out.
async fn expired_ask(tb: &Testbed, item: letopis_core::ids::ItemId) {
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
        .unwrap();
}

/// The count equals what the inbox lists. Below the limit the deferred cases stand
/// visible: two open proposals, one deferred whose week is up joins them and one
/// whose week is not up stays out — the proposals part is three — and an expired, an
/// answered and a closed-item ask stay out while two asks for one item count once;
/// the number is exactly the two lists' lengths together. Past the limit the cut:
/// 51 more open proposals cut the list to [`INBOX_LIMIT`], and the count cuts with
/// it.
#[tokio::test]
async fn the_count_equals_what_the_inbox_lists() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Below the limit: two open proposals…
    tb.seed_open_links(2).await;
    // …a deferred proposal whose week is up: decided at the start, the week is up
    // after the advance below, so it joins the list…
    let week_up = tb.seed_open_links(1).await.remove(0);
    proposals::decide(&deps, week_up, ProposalDecision::NotNow)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 7));
    // …and one decided now, whose week is not up: it stays out.
    let week_not_up = tb.seed_open_links(1).await.remove(0);
    proposals::decide(&deps, week_not_up, ProposalDecision::NotNow)
        .await
        .unwrap();
    // The asks: one listed, one answered, one expired, one about a closed item,
    // two for one item (one entry) and one event ask.
    let listed = tb.seed(ItemKind::Task, "Listed").await;
    attention::record_ask(&deps, AskSurface::Review, Some(listed), None, None)
        .await
        .unwrap();
    let answered = tb.seed(ItemKind::Task, "Answered").await;
    attention::record_ask(&deps, AskSurface::Review, Some(answered), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(answered), None, "done")
        .await
        .unwrap();
    let expired = tb.seed(ItemKind::Task, "Expired").await;
    expired_ask(&tb, expired).await;
    let closed = tb.seed(ItemKind::Task, "Closed").await;
    tb.set_status(closed, ItemStatus::Done).await;
    attention::record_ask(&deps, AskSurface::Review, Some(closed), None, None)
        .await
        .unwrap();
    let twice = tb.seed(ItemKind::Task, "Asked twice").await;
    attention::record_ask(&deps, AskSurface::Review, Some(twice), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(1));
    attention::record_ask(&deps, AskSurface::Review, Some(twice), None, None)
        .await
        .unwrap();
    let event = tb.seed(ItemKind::Event, "Landlord meeting").await;
    attention::record_ask(&deps, AskSurface::Event, Some(event), None, None)
        .await
        .unwrap();

    // Below the limit: three proposals and three asks stand, and the count is
    // their lengths together.
    let count = proposals::inbox_count(&deps).await.unwrap();
    let inbox = proposals::inbox(&deps).await.unwrap();
    let asks = review::open_asks(&deps).await.unwrap();
    assert_eq!(
        inbox.len(),
        3,
        "two open and the deferred one whose week is up; the not-yet-up one stays out"
    );
    assert_eq!(
        asks.len(),
        3,
        "listed, twice (once) and event; expired, answered and closed stay out"
    );
    assert_eq!(
        count as usize,
        inbox.len() + asks.len(),
        "the count is the two lists together"
    );
    assert_eq!(count, 6, "three proposals and three asks below the limit");

    // Past the limit: 51 more open proposals cut the list to the limit, and the
    // count cuts with it.
    tb.seed_open_links(51).await;
    let count = proposals::inbox_count(&deps).await.unwrap();
    let inbox = proposals::inbox(&deps).await.unwrap();
    let asks = review::open_asks(&deps).await.unwrap();
    assert_eq!(
        inbox.len(),
        INBOX_LIMIT as usize,
        "the backlog cuts to the limit"
    );
    assert_eq!(
        count as usize,
        inbox.len() + asks.len(),
        "the count is the two lists together"
    );
    assert_eq!(count, INBOX_LIMIT + 3);
}
