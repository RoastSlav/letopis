//! A turn where Bayun answered about something specific records the
//! items it was about (`"about": [<numbers>]` → the key-value store), and the recent
//! conversation renders them, so a later "what do you mean?" can be answered.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::error::StoreError;
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::{Clock, KvStore, TurnRepo};
use letopis_engine::answer::Bayun;
use letopis_testkit::{Hook, HookedStore};
use serde_json::json;
use std::sync::Arc;

/// An answer with `"about": [1]` records the item it was about; the next question's
/// context shows the recorded turn with its "about" suffix, so "what do you mean?" is
/// answerable.
#[tokio::test]
async fn a_recorded_about_answers_a_later_what_do_you_mean() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump").await;
    let first = tb.save_enriched_capture("is the welder pump fixed?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "What do you mean — fixed, or still to be fixed?", "show": [], "about": [1]}),
    );

    Bayun::new(tb.deps())
        .answer_full(&tb.load(first).await, "is the welder pump fixed?")
        .await
        .unwrap();

    // The record is bookkeeping under the turn's key.
    let keys = tb.store.kv_keys("answer_about:").await.unwrap();
    assert_eq!(keys.len(), 1, "one about-record: {keys:?}");

    let follow_up = tb.save_enriched_capture("what do you mean?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The item \"Welder pump\" on your list.", "show": []}),
    );

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(follow_up).await, "what do you mean?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("[about:"),
        "the recorded turn carries its about: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("Welder pump"),
        "the item the turn was about is named: {}",
        requests[1].user
    );
    assert!(
        answer.text.contains("Welder pump"),
        "the follow-up is answered: {}",
        answer.text
    );
}

/// An answer without `"about"` records nothing: no key, no suffix.
#[tokio::test]
async fn an_answer_without_about_records_nothing() {
    let tb = Testbed::new();
    let capture = tb.save_enriched_capture("hello?").await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Hi!", "show": []}));

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "hello?")
        .await
        .unwrap();

    let keys = tb.store.kv_keys("answer_about:").await.unwrap();
    assert!(keys.is_empty(), "nothing recorded: {keys:?}");
    // The stored turn is the answer text, plain.
    let turns = tb
        .store
        .recent_turns("dm", tb.clock.now(), 5)
        .await
        .unwrap();
    assert!(turns.iter().any(|turn| turn.text == "Hi!"));
}

/// The about-records of the recent turns are read once, in one batch: with `kv_get`
/// refused by the hook — the answer flow's only single-key read is the about read, so
/// refusing it stands for refusing the `answer_about:` keys — the follow-up's context
/// still carries the recorded turn's suffix, because the batched `kv_get_many` read
/// has its own hook and succeeds. Without the batch, the per-turn reads fail and the
/// line stays plain.
#[tokio::test]
async fn about_suffixes_are_read_in_one_batch() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump").await;
    let first = tb.save_enriched_capture("is the welder pump fixed?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "What do you mean — fixed, or still to be fixed?", "show": [], "about": [1]}),
    );
    Bayun::new(tb.deps())
        .answer_full(&tb.load(first).await, "is the welder pump fixed?")
        .await
        .unwrap();

    // `kv_get` is refused from here on; everything else passes.
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "kv_get" {
            Hook::Fail(StoreError::Backend("kv_get is down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let follow_up = tb.save_enriched_capture("what do you mean?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The item \"Welder pump\" on your list.", "show": []}),
    );
    Bayun::new(deps)
        .answer_full(&tb.load(follow_up).await, "what do you mean?")
        .await
        .unwrap();

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("[about: \"Welder pump\""),
        "the batched read carries the whole suffix: {}",
        requests[1].user
    );
}

/// A failed batch read keeps every line plain: with `kv_get_many` refused by the
/// hook, the follow-up answer still succeeds, the earlier turn's line is in the
/// request, and no `[about:` suffix rides along — the warning path, not a failure.
#[tokio::test]
async fn a_failed_batch_read_keeps_the_lines_plain() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump").await;
    let first = tb.save_enriched_capture("is the welder pump fixed?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "What do you mean — fixed, or still to be fixed?", "show": [], "about": [1]}),
    );
    Bayun::new(tb.deps())
        .answer_full(&tb.load(first).await, "is the welder pump fixed?")
        .await
        .unwrap();

    // `kv_get_many` is refused from here on; everything else passes.
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "kv_get_many" {
            Hook::Fail(StoreError::Backend(
                "kv_get_many is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let follow_up = tb.save_enriched_capture("what do you mean?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The item \"Welder pump\" on your list.", "show": []}),
    );
    let answer = Bayun::new(deps)
        .answer_full(&tb.load(follow_up).await, "what do you mean?")
        .await
        .unwrap();
    assert_eq!(
        answer.text, "The item \"Welder pump\" on your list.",
        "the answer still succeeds: {}",
        answer.text
    );

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1].user.contains("is the welder pump fixed?"),
        "the earlier turn's line is in the request: {}",
        requests[1].user
    );
    assert!(
        requests[1]
            .user
            .contains("What do you mean — fixed, or still to be fixed?"),
        "the assistant's earlier line stays in the request: {}",
        requests[1].user
    );
    assert!(
        !requests[1].user.contains("[about:"),
        "the failed read keeps the lines plain: {}",
        requests[1].user
    );
}

/// About-records never pile up — after a new record, the oldest
/// beyond the cap of 100 are gone. The seeded records use deliberately ordered turn
/// ids (UUIDv7 sorts chronologically) that are older than anything the answer can
/// produce, so the pruned ones are exactly the oldest seeded ones.
#[tokio::test]
async fn old_about_records_are_pruned() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Welder pump").await;
    let mut oldest = String::new();
    let mut newest = String::new();
    for n in 1..=105u32 {
        let turn: letopis_core::ids::TurnId =
            format!("01800000-0000-7000-8000-{n:012x}").parse().unwrap();
        let key = format!("answer_about:{turn}");
        if n == 1 {
            oldest = key.clone();
        }
        if n == 105 {
            newest = key.clone();
        }
        tb.store.kv_set(&key, &json!([])).await.unwrap();
    }
    let capture = tb.save_enriched_capture("is the welder pump fixed?").await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Yes.", "show": [], "about": [1]}),
    );

    Bayun::new(tb.deps())
        .answer_full(&tb.load(capture).await, "is the welder pump fixed?")
        .await
        .unwrap();

    let keys = tb.store.kv_keys("answer_about:").await.unwrap();
    assert_eq!(keys.len(), 100, "the cap of 100 holds: {}", keys.len());
    assert!(!keys.contains(&oldest), "the oldest record is pruned");
    assert!(
        keys.contains(&newest),
        "the newest seeded record stays: {keys:?}"
    );
}
