//! "I don't have it" is checked in code: a reply with `"found": false`
//! earns one wider pass (the same collection, a wider budget, so the cut items join) and
//! one more question to the model; only then may an answer say it doesn't know.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::ItemDraft;
use letopis_core::ids::CaptureId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::Clock;
use letopis_engine::answer::Bayun;
use serde_json::json;

/// A tiny budget: the top item is always shown, the second one is cut (the fill
/// rule) — the wider pass must bring it back.
const TINY_BUDGET: usize = 15;

/// Seeds the two candidates and the capture both tests share. The top item ("fixed
/// yesterday" matches three question words) outranks the second ("welder pump", two);
/// the tiny budget shows only the top one.
async fn seeded_testbed() -> (Testbed, letopis_core::ids::CaptureId) {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump fixed yesterday").await;
    tb.seed(ItemKind::Task, "Order new welder pump").await;
    let id = tb
        .save_capture_with("is the welder pump fixed?", Sensitivity::Normal)
        .await;
    (tb, id)
}

/// A first reply with `found: false` runs one wider pass: the cut item joins the
/// context, the model is asked again, and the second reply — which uses the newly found
/// item — is the answer.
#[tokio::test]
async fn a_found_false_reply_gets_one_wider_pass_that_shows_the_cut_item() {
    let (tb, id) = seeded_testbed().await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "I don't have that.", "show": [], "found": false}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Yes — \"Order new welder pump\" is on your list.", "show": []}),
    );

    let answer = Bayun::with_tokens(tb.deps(), TINY_BUDGET)
        .answer_full(&tb.load(id).await, "is the welder pump fixed?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2, "exactly one wider pass, then the answer");
    assert!(
        requests[0].user.contains("Welder pump fixed yesterday"),
        "the top item was shown: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("Order new welder pump"),
        "the second item was cut by the tiny budget: {}",
        requests[0].user
    );
    assert!(
        requests[1].user.contains("Order new welder pump"),
        "the wider pass shows the cut item: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("found: false"),
        "the model is told why it is asked again: {}",
        requests[1].user
    );
    assert_eq!(
        answer.text, "Yes — \"Order new welder pump\" is on your list.",
        "the second reply is the answer"
    );
}

/// A second `found: false` is accepted: the wider pass runs at most once, and the
/// "I don't know" stands after it.
#[tokio::test]
async fn a_second_found_false_is_accepted_without_a_third_pass() {
    let (tb, id) = seeded_testbed().await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "I don't have that.", "show": [], "found": false}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Still nothing on that.", "show": [], "found": false}),
    );

    let answer = Bayun::with_tokens(tb.deps(), TINY_BUDGET)
        .answer_full(&tb.load(id).await, "is the welder pump fixed?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(
        requests.len(),
        2,
        "no third pass: the wider pass runs at most once"
    );
    assert_eq!(answer.text, "Still nothing on that.");
}

/// A reply without the `found` flag is a found answer: no wider pass, one request.
#[tokio::test]
async fn a_reply_without_the_flag_gets_no_wider_pass() {
    let (tb, id) = seeded_testbed().await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Yes — \"Welder pump fixed yesterday\".", "show": []}),
    );

    let answer = Bayun::with_tokens(tb.deps(), TINY_BUDGET)
        .answer_full(&tb.load(id).await, "is the welder pump fixed?")
        .await
        .unwrap();

    assert_eq!(tb.models.requests_for(Role::Chat).len(), 1);
    assert_eq!(answer.text, "Yes — \"Welder pump fixed yesterday\".");
}

/// Files one item from one capture, optionally dormant, as a filing run would.
async fn file_item_from(tb: &Testbed, capture: CaptureId, title: &str, dormant: bool) {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.dormant = dormant;
    tb.seed_draft_in(draft, Some(capture), tb.clock.now()).await;
}

/// The wider pass renumbers the knowledge — and the tools' records
/// of it. The context keeps the search order (no reordering on question
/// words), so the wider context's second item is the dormant one; `expand 2` must
/// read the new second item's capture, not refuse on the stale numbering.
#[tokio::test]
async fn the_wider_pass_renumbers_what_the_tools_see() {
    let tb = Testbed::new();
    // Scores: "Car soldering idea" 6.0 (awake), "Soldering kit idea" 4.0 (dormant),
    // "Car" 2.0 (awake). The search order stands: [A, B, C] — the second is the
    // dormant one.
    let cap_a = tb.save_enriched_capture("I bought a soldering kit").await;
    file_item_from(&tb, cap_a, "Car soldering idea", false).await;
    let cap_b = tb
        .save_enriched_capture("the car needs roof rack straps")
        .await;
    file_item_from(&tb, cap_b, "Soldering kit idea", true).await;
    let cap_c = tb
        .save_enriched_capture("the car kit lives in the garage")
        .await;
    file_item_from(&tb, cap_c, "Car", false).await;
    let question = tb
        .save_enriched_capture("new idea for the car or soldering?")
        .await;

    // First pass: found:false. Second pass: expand number 2 — the wider context's
    // second item is the dormant "Soldering kit idea" (the search order stands), so its
    // capture comes back, not the third item's.
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "nothing fits", "show": [], "found": false}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"tool": "expand", "args": {"number": 2}}));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "done", "show": []}));

    Bayun::with_tokens(tb.deps(), TINY_BUDGET)
        .answer_full(
            &tb.load(question).await,
            "new idea for the car or soldering?",
        )
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 3, "first pass, wider pass, answer");
    assert!(
        requests[2].user.contains("TOOL RESULT (expand)"),
        "the tool ran: {}",
        requests[2].user
    );
    assert!(
        requests[2].user.contains("the car needs roof rack straps"),
        "expand 2 read the wider context's item 2's capture: {}",
        requests[2].user
    );
    assert!(
        !requests[2].user.contains("the car kit lives in the garage"),
        "the third item's capture is not item 2: {}",
        requests[2].user
    );
    assert!(
        !requests[2].user.contains("not in the knowledge shown"),
        "the numbering is the wider context's, not the stale one: {}",
        requests[2].user
    );
}
