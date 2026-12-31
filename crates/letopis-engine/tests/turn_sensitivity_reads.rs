//! A prompt that shows turns goes out at the strictest sensitivity of them.

// Test code fails loudly on broken preconditions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::ids::TurnId;
use letopis_core::item::Sensitivity;
use letopis_core::model::Role;
use letopis_core::ports::{Clock, TurnRepo};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::answer::Bayun;
use letopis_engine::quick_pass::QuickPass;
use letopis_testkit::FilingReply;
use serde_json::json;

/// Stores a capture-less turn on the `dm` channel a minute ago at `level`.
async fn earlier_turn(tb: &Testbed, speaker: Speaker, level: Sensitivity) {
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker,
            text: "something said earlier".to_string(),
            capture: None,
            sensitivity: level,
            at: tb.clock.now() - SignedDuration::from_mins(1),
        })
        .await
        .unwrap();
}

fn empty_filing() -> serde_json::Value {
    FilingReply::new("capture").build()
}

/// The quick-pass request for a new Normal capture is `Sensitive` when a recent turn on the
/// channel is; with only Normal turns it stays `Normal`.
#[tokio::test]
async fn the_quick_pass_request_follows_a_sensitive_recent_turn() {
    let tb = Testbed::new();
    earlier_turn(&tb, Speaker::Bayun, Sensitivity::Sensitive).await;
    tb.models.answer_json(Role::QuickPass, empty_filing());
    let id = tb.save_enriched_capture("a plain message").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    let requests = tb.models.requests_for(Role::QuickPass);
    assert_eq!(requests[0].sensitivity, Sensitivity::Sensitive);

    let plain = Testbed::new();
    earlier_turn(&plain, Speaker::Bayun, Sensitivity::Normal).await;
    plain.models.answer_json(Role::QuickPass, empty_filing());
    let id = plain.save_enriched_capture("a plain message").await;
    QuickPass::new(plain.deps()).file(id).await.unwrap();
    let requests = plain.models.requests_for(Role::QuickPass);
    assert_eq!(requests[0].sensitivity, Sensitivity::Normal);
}

/// The answer request likewise.
#[tokio::test]
async fn the_answer_request_follows_a_sensitive_recent_turn() {
    let tb = Testbed::new();
    earlier_turn(&tb, Speaker::Bayun, Sensitivity::Sensitive).await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Fine.", "show": []}));
    let text = "a plain question";
    let id = tb.save_enriched_capture(text).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, text)
        .await
        .unwrap();
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests[0].sensitivity, Sensitivity::Sensitive);
}
