//! Ideas get a marker, not a trigger: a dormant item's line carries
//! `dormant since <year-month>` from the item's own dates, and the context order
//! stays the search order whatever the question says — no awake-first re-sort on
//! question words.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::change::ItemDraft;
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_engine::answer::Bayun;
use serde_json::json;

/// A dormant item's line carries the marker.
#[tokio::test]
async fn a_dormant_items_line_carries_the_marker() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Candle kit for Maria");
    draft.dormant = true;
    tb.seed_draft(draft).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "A candle kit.", "show": []}));
    let question = "what candle kits do I know?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("dormant since 2026-12"),
        "the dormant marker is on the line: {}",
        requests[0].user
    );
}

/// The marker comes from the item's own dates, not the question's day: months pass
/// before the question is asked, and the line still says when the item went dormant.
#[tokio::test]
async fn the_marker_comes_from_the_items_own_dates_not_the_questions_day() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Candle kit for Maria");
    draft.dormant = true;
    tb.seed_draft(draft).await;
    // Months pass before the question is asked.
    tb.clock.advance(SignedDuration::from_hours(24 * 90));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "A candle kit.", "show": []}));
    let question = "what candle kits do I know?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[0].user.contains("dormant since 2026-12"),
        "the marker is the item's own month: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("dormant since 2027-03"),
        "the question's day is not the marker: {}",
        requests[0].user
    );
}

/// The context order is the search order, whatever the
/// question's wording. The dormant item scores higher on the question's words, so it
/// ranks first — the old "ideas" trigger used to reorder awake items first.
#[tokio::test]
async fn the_context_order_is_the_search_order_whatever_the_question_says() {
    let tb = Testbed::new();
    let mut dormant = ItemDraft::new(ItemKind::Intention, "Gift idea: candle kit");
    dormant.dormant = true;
    tb.seed_draft(dormant).await;
    tb.seed_draft(ItemDraft::new(ItemKind::Intention, "Gift"))
        .await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Ideas.", "show": []}));
    // The old trigger wording: "idea" in the question used to reorder the context.
    let question = "what gift idea is best?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    let after = requests[0]
        .user
        .split_once("KNOWLEDGE (cite items by their title):\n")
        .expect("the knowledge section")
        .1;
    let lines: Vec<&str> = after
        .lines()
        .take_while(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 2, "both items are shown: {lines:?}");
    assert!(
        lines[0].contains("candle kit") && lines[0].contains("dormant since 2026-12"),
        "the top search hit keeps its place, marker on the line: {}",
        lines[0]
    );
    assert!(
        lines[1].contains("\"Gift\"") && !lines[1].contains("dormant"),
        "the second item follows the search order, unmarked: {}",
        lines[1]
    );
}
