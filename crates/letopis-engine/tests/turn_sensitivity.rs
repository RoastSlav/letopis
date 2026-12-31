//! Turns and captures follow what the filing marks sensitive.

// Test code fails loudly on broken preconditions.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, TurnId};
use letopis_core::item::Sensitivity;
use letopis_core::model::Role;
use letopis_core::ports::{Clock, TurnRepo};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::answer::Bayun;
use letopis_engine::quick_pass::QuickPass;
use letopis_testkit::{FilingItem, FilingReply, Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A filing reply with one new note, `sensitive` or not.
fn filing(title: &str, sensitive: bool) -> Value {
    let mut reply = FilingReply::new("capture");
    reply.item(FilingItem::new("note", title).sensitive(sensitive));
    reply.build()
}

/// Stores the user's turn for `capture` the way the answer step does, before filing.
async fn seed_owner_turn(tb: &Testbed, capture: CaptureId, text: &str) {
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::User,
            text: text.to_string(),
            capture: Some(capture),
            sensitivity: Sensitivity::Normal,
            at: tb.clock.now(),
        })
        .await
        .unwrap();
}

async fn turn_levels(tb: &Testbed) -> Vec<Sensitivity> {
    tb.store
        .recent_turns("dm", jiff::Timestamp::UNIX_EPOCH, 20)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.sensitivity)
        .collect()
}

/// A filing that marks a new item sensitive raises its capture and its stored owner turn.
#[tokio::test]
async fn a_sensitive_filing_raises_its_capture_and_turn() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, filing("Blood pressure is high", true));
    let id = tb.save_enriched_capture("my blood pressure is high").await;
    seed_owner_turn(&tb, id, "my blood pressure is high").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.input.sensitivity, Sensitivity::Sensitive);
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Sensitive]);
}

/// A filing with no sensitive flag leaves the capture and its turn `Normal`.
#[tokio::test]
async fn a_plain_filing_leaves_capture_and_turn_normal() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, filing("Bike tyres are worn", false));
    let id = tb.save_enriched_capture("the bike tyres are worn").await;
    seed_owner_turn(&tb, id, "the bike tyres are worn").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.input.sensitivity, Sensitivity::Normal);
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Normal]);
}

/// Only the filed capture's turns rise; another capture's turn stays `Normal`.
#[tokio::test]
async fn only_the_filed_captures_turns_rise() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, filing("Blood pressure is high", true));
    let other = tb.save_enriched_capture("something else").await;
    seed_owner_turn(&tb, other, "something else").await;
    let id = tb.save_enriched_capture("my blood pressure is high").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Normal]);
    assert_eq!(tb.load(other).await.input.sensitivity, Sensitivity::Normal);
}

/// The answer step runs on the reloaded capture, so the user turn it writes after a
/// sensitive filing is `Sensitive`, and so is Bayun's reply.
#[tokio::test]
async fn the_answer_after_a_sensitive_filing_writes_sensitive_turns() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, filing("Blood pressure is high", true));
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Noted.", "show": []}));
    let text = "my blood pressure is high";
    let id = tb.save_enriched_capture(text).await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, text)
        .await
        .unwrap();
    assert_eq!(
        turn_levels(&tb).await,
        vec![Sensitivity::Sensitive, Sensitivity::Sensitive]
    );
}

/// A reply with only the given `people` and `self` parts.
fn people_and_self(people: Value, own: Value) -> Value {
    let mut reply = FilingReply::new("capture");
    reply
        .people(people)
        .verdicts(json!([]))
        .met(json!([]))
        .owner(own);
    reply.build()
}

/// A sensitive person fact raises the capture and its turn.
#[tokio::test]
async fn a_sensitive_person_raises_the_capture_and_turn() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        people_and_self(
            json!([{"name": "Maria", "facts": ["has diabetes"], "aliases": [], "sensitive": true}]),
            Value::Null,
        ),
    );
    let id = tb.save_enriched_capture("Maria has diabetes").await;
    seed_owner_turn(&tb, id, "Maria has diabetes").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.input.sensitivity, Sensitivity::Sensitive);
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Sensitive]);
}

/// A sensitive fact about the user raises the capture and its turn.
#[tokio::test]
async fn a_sensitive_self_fact_raises_the_capture_and_turn() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        people_and_self(
            json!([]),
            json!({"name": "Georgi", "facts": ["takes antidepressants"], "sensitive": true}),
        ),
    );
    let id = tb.save_enriched_capture("I take antidepressants").await;
    seed_owner_turn(&tb, id, "I take antidepressants").await;
    QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.input.sensitivity, Sensitivity::Sensitive);
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Sensitive]);
}

/// The raise happens before the change set is applied: when the apply fails and the retry's
/// reply flags nothing, the capture and its turn are still `Sensitive`.
#[tokio::test]
async fn a_failed_apply_still_leaves_the_text_raised_for_the_retry() {
    let tb = Testbed::new();
    let applies = std::sync::Arc::new(AtomicUsize::new(0));
    let store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "apply" && applies.fetch_add(1, Ordering::SeqCst) == 0 {
            return Hook::Fail(StoreError::Backend("store blip".into()));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    tb.models
        .answer_json(Role::QuickPass, filing("Blood pressure is high", true));
    tb.models
        .answer_json(Role::QuickPass, filing("Blood pressure", false));
    let id = tb.save_enriched_capture("my blood pressure is high").await;
    seed_owner_turn(&tb, id, "my blood pressure is high").await;
    assert!(QuickPass::new(deps.clone()).file(id).await.is_err());
    QuickPass::new(deps).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.input.sensitivity, Sensitivity::Sensitive);
    assert_eq!(turn_levels(&tb).await, vec![Sensitivity::Sensitive]);
}
