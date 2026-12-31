//! The `expand` tool: the answer step reads the original message(s)
//! behind a numbered item (`item_captures` → `captures`), and reading a stricter
//! capture raises the answer's sensitivity.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::ItemDraft;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, ItemRead};
use letopis_engine::answer::Bayun;
use letopis_engine::tools::{AnswerState, Expand, Tool, ToolCtx};
use serde_json::json;
use std::sync::Mutex;

/// `expand {"number": 1}` reads the original message behind the shown item: the tool
/// result carries what the user actually said.
#[tokio::test]
async fn expand_reads_the_original_message_behind_an_item() {
    let tb = Testbed::new();
    let capture = tb
        .save_capture_with(
            "bought a soldering kit for 30 € at the mall",
            Sensitivity::Normal,
        )
        .await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Soldering kit"),
        Some(capture),
        tb.clock.now(),
    )
    .await;
    tb.models
        .answer_json(Role::Chat, json!({"tool": "expand", "args": {"number": 1}}));
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "A soldering kit, 30 €.", "show": []}),
    );

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "what soldering kit?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("TOOL RESULT (expand)"),
        "the tool ran: {}",
        requests[1].user
    );
    assert!(
        requests[1]
            .user
            .contains("bought a soldering kit for 30 € at the mall"),
        "the original message reached the model: {}",
        requests[1].user
    );
    assert_eq!(answer.text, "A soldering kit, 30 €.");
}

/// A `Sensitive` message behind an item reaches the model through `expand`, and the
/// answer stays sensitive: the request after the tool read goes at the strictest
/// thing gathered.
#[tokio::test]
async fn expand_reads_a_sensitive_message_and_the_answer_stays_local() {
    let tb = Testbed::new();
    let question = tb
        .save_capture_with("what is the garage code?", Sensitivity::Normal)
        .await;
    let secret = tb
        .save_capture_with("the garage code is 4321", Sensitivity::Sensitive)
        .await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Garage code"),
        Some(secret),
        tb.clock.now(),
    )
    .await;
    tb.models
        .answer_json(Role::Chat, json!({"tool": "expand", "args": {"number": 1}}));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));

    Bayun::new(tb.deps())
        .answer_full(&tb.load(question).await, "what is the garage code?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("4321"),
        "the sensitive message reached the model through expand: {}",
        requests[1].user
    );
    assert_eq!(
        requests[1].sensitivity,
        Sensitivity::Sensitive,
        "the answer stays sensitive after the tool read"
    );
}

/// The tool itself, independent of how the context was built: `expand` reads the
/// original message and raises the answer's sensitivity when that message is
/// `Sensitive`.
#[tokio::test]
async fn expand_raises_the_sensitivity_of_a_sensitive_message() {
    let tb = Testbed::new();
    let secret = tb
        .save_capture_with("the garage code is 4321", Sensitivity::Sensitive)
        .await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, "Garage code"),
        Some(secret),
        tb.clock.now(),
    )
    .await;
    let item = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery {
            capture: Some(secret),
            ..Default::default()
        })
        .await
        .unwrap()
        .remove(0);
    let ctx = ToolCtx {
        deps: tb.deps(),
        numbered_images: Vec::new(),
        allowed_urls: Mutex::new(Vec::new()),
        sensitivity: Mutex::new(Sensitivity::Normal),
        shown: Mutex::new(Vec::new()),
        state: AnswerState::new("the user's own words"),
        numbered_items: Mutex::new(vec![item.id]),
        numbered_pages: Vec::new(),
        capture: None,
    };

    let out = Expand.call(&json!({"number": 1}), &ctx).await.unwrap();

    assert!(
        out.contains("the garage code is 4321"),
        "the message is read: {out}"
    );
    assert_eq!(
        *ctx.sensitivity.lock().unwrap(),
        Sensitivity::Sensitive,
        "reading a sensitive message raised the answer"
    );
}

/// A number that is not in the knowledge shown is refused with a message the model can
/// act on — and the answer stands.
#[tokio::test]
async fn expand_refuses_a_number_that_is_not_shown() {
    let tb = Testbed::new();
    let capture = tb.save_enriched_capture("tell me about the kitchen").await;
    tb.models
        .answer_json(Role::Chat, json!({"tool": "expand", "args": {"number": 9}}));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "ok", "show": []}));

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "tell me about the kitchen")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("not in the knowledge shown"),
        "the refusal says why: {}",
        requests[1].user
    );
}
