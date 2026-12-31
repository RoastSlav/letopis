//! The attention ledger: record, answer, the subject's recent asks, and the
//! day's budget — asked per local day in the user's time zone (the fake clock is
//! Europe/Sofia, UTC+2 in December).

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::attention::AskSurface;
use letopis_core::chat::{ChannelRef, MessageRef};
use letopis_core::item::ItemKind;
use letopis_engine::attention;
use letopis_testkit::fixtures;

/// Record and answer round-trip through the engine module: the ask is on the ledger
/// with its subject, the answer stamps it, and the subject's recent asks carry it.
#[tokio::test]
async fn record_and_answer_round_trip() {
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let deps = tb.deps();
    let now = deps.clock.now();
    // Act: record an ask about the item, then answer it.
    let ask = attention::record_ask(
        &deps,
        AskSurface::Review,
        Some(item),
        None,
        Some(MessageRef {
            channel: ChannelRef("dm".to_string()),
            id: "msg-1".to_string(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(ask.surface, AskSurface::Review);
    assert_eq!(ask.subject_item, Some(item));
    assert_eq!(ask.asked_at, now);
    attention::record_answer(&deps, AskSurface::Review, Some(item), None, "notnow")
        .await
        .unwrap();
    // Assert: the subject's recent asks carry the answer.
    let asked = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    assert_eq!(asked.len(), 1, "one ask about the item");
    assert_eq!(asked[0].answered_at, Some(now));
    assert_eq!(asked[0].answer.as_deref(), Some("notnow"));
    // A press with no open ask records nothing and is not an error.
    attention::record_answer(&deps, AskSurface::Review, None, None, "done")
        .await
        .unwrap();
}

/// The day's count is per local day in the user's time zone: an ask at 22:30 UTC is
/// already 00:30 the next day in Sofia, and belongs to that day.
#[tokio::test]
async fn asks_today_counts_the_owner_local_day() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    // 2026-12-07 21:00 UTC is 23:00 on Dec 7 in Sofia: yesterday.
    tb.clock.set(fixtures::ts("2026-12-07T21:00:00Z"));
    attention::record_ask(&deps, AskSurface::Proposal, Some(item), None, None)
        .await
        .unwrap();
    // 2026-12-07 22:30 UTC is 00:30 on Dec 8 in Sofia: today.
    tb.clock.set(fixtures::ts("2026-12-07T22:30:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // The clock is back at 2026-12-08 10:00 UTC (12:00 Sofia).
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    assert_eq!(
        attention::asks_today(&deps, &AskSurface::ALL)
            .await
            .unwrap(),
        1,
        "only the ask inside the local day counts"
    );
    assert_eq!(
        attention::asks_today(&deps, std::slice::from_ref(&AskSurface::Proposal))
            .await
            .unwrap(),
        0,
        "the proposal ask was yesterday"
    );
}

/// The budget: proposals take at most their 3, and the review takes what is left of the
/// day's 8 — never more than its 5.
#[tokio::test]
async fn the_budget_leaves_the_review_what_proposals_do_not_use() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    // Four proposal asks today: the proposal room is gone, and the review's is what is
    // left of 8 — 4, not 5.
    for _ in 0..4 {
        attention::record_ask(&deps, AskSurface::Proposal, Some(item), None, None)
            .await
            .unwrap();
    }
    assert_eq!(attention::proposal_room(&deps).await.unwrap(), 0);
    assert_eq!(attention::review_room(&deps).await.unwrap(), 4);
    // One review ask on top: the review's room is 3 now.
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    assert_eq!(attention::review_room(&deps).await.unwrap(), 3);
    // And the proposal room stays gone: the proposal cap counts proposal asks only.
    assert_eq!(attention::proposal_room(&deps).await.unwrap(), 0);
}
