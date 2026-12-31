//! The quick pass's `"self"` output against the in-memory store, scripted models and a
//! fake clock: the user Person item and its mark, self facts as notes
//! about the user, the me page picking a fact up, the undo retracting it, the weight
//! history the `changes` verdict keeps, the placeholder owner before a name was ever
//! given, and the marker living and dying with the change log.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::dream;
use jiff::SignedDuration;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind, UndoTarget};
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::pages::{ME_OWNER_KEY, PageScope};
use letopis_core::ports::{Clock, ItemQuery, ItemRead, KnowledgeWrite, KvStore, PageRead};
use letopis_engine::dream::Budget;
use letopis_engine::dream::pages::Pages;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::undo::Undoer;
use letopis_testkit::filing::FilingReply;
use letopis_testkit::fixtures::ts;
use serde_json::json;

/// A reply with only the `"self"` part filled.
fn self_reply(value: serde_json::Value) -> serde_json::Value {
    FilingReply::new("capture")
        .verdicts(json!([]))
        .met(json!([]))
        .owner(value)
        .build()
}

/// A preference said → the user Person item, its kv mark, a note about them,
/// and the me page picking the fact up; the undo takes the note and its block with it.
#[tokio::test]
async fn a_preference_about_the_owner_lands_on_the_me_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    tb.models.answer_json(
        Role::QuickPass,
        self_reply(json!({ "name": "Georgi", "facts": ["likes black coffee"] })),
    );
    let (_capture, run) = tb.file("My name is Georgi and I like black coffee").await;
    let run = run.expect("the filing changed something");
    // The user Person exists, and the kv marks it.
    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 1, "one owner Person");
    let owner = people[0].id;
    let kv = tb
        .store
        .kv_get(ME_OWNER_KEY)
        .await
        .unwrap()
        .expect("the kv");
    assert_eq!(
        kv["item"],
        json!(owner.to_string()),
        "the kv marks the owner"
    );
    // The fact is a note about the user, the body carrying it whole.
    let notes = tb
        .store
        .list_items(&ItemQuery {
            person: Some(owner),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(notes.len(), 1, "one note about the owner");
    assert_eq!(notes[0].title, "likes black coffee");
    assert_eq!(notes[0].body, "likes black coffee");
    // The me page picks the fact up on the next night: one build call, the block cites
    // the note.
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "About you", "blocks": [{"text": "likes black coffee", "based_on": [1]}]}]}),
    );
    let report = Pages::new(tb.deps())
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();
    assert!(report.me_page_created, "the me page is created");
    let me = tb
        .store
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("the me page");
    assert!(
        me.sections
            .iter()
            .any(|s| s.blocks.iter().any(|b| b.based_on.contains(&notes[0].id))),
        "the me page cites the fact"
    );
    // Undo the filing: the note dies, and its block is retracted with it — no model call.
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    let me = tb
        .store
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("the me page");
    assert!(
        !me.sections
            .iter()
            .any(|s| s.blocks.iter().any(|b| b.based_on.contains(&notes[0].id))),
        "the undo retracted the block"
    );
}

/// "I weigh 82 now" after "85 kg" — the old note is a candidate, the model
/// gives it a `changes` verdict, and both values are kept with dates (a supersede,
/// never an overwrite, and no special handling in the engine).
#[tokio::test]
async fn a_changed_weight_keeps_both_values_with_dates() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        self_reply(json!({ "name": "Georgi", "facts": ["weight 85 kg"] })),
    );
    tb.file("My name is Georgi and my weight is 85 kg").await;
    // Months later a new weight: the word search finds the old note ("weight"), so the
    // model can give it a verdict.
    tb.clock.advance(SignedDuration::from_hours(24 * 170));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture",
            "items": [], "people": [], "projects": [], "updates": [],
            "verdicts": [{"item": 1, "verdict": "changes", "details": "weight 82 kg"}],
            "met": [], "preferences": [], "word_fixes": [], "self": null,
        }),
    );
    tb.file("my weight is 82 now").await;
    // Both values are kept with dates; nothing was overwritten, nothing duplicated.
    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let notes = tb
        .store
        .list_items(&ItemQuery {
            person: Some(people[0].id),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(notes.len(), 1, "the note was changed, not duplicated");
    assert!(notes[0].body.contains("82"), "the new weight stands");
    assert!(notes[0].body.contains("85"), "the old weight is kept");
    assert!(
        notes[0].body.contains("earlier:"),
        "the old value is kept as a dated line"
    );
}

/// Self facts are never dropped for lack of a name — the first
/// facts with no owner create a placeholder Person in the same change set, the facts
/// hang on them, and the user marker is set (through the change log, items 5–6).
#[tokio::test]
async fn self_facts_without_a_name_get_a_placeholder_owner() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        self_reply(json!({ "name": null, "facts": ["likes tea"] })),
    );
    let id = tb.save_enriched_capture("I like tea").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    assert!(outcome.run.is_some(), "the fact was filed");

    // The placeholder owner and the fact about them.
    let people = tb
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(people.len(), 1, "one owner was made");
    assert_eq!(people[0].title, "the owner", "the placeholder title");
    let notes = tb
        .store
        .list_items(&ItemQuery {
            person: Some(people[0].id),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(notes.len(), 1, "the fact is kept");
    assert!(notes[0].body.contains("tea"), "{}", notes[0].body);

    // The marker points at the placeholder.
    let owner = letopis_engine::dream::pages::owner_item(&tb.deps())
        .await
        .unwrap();
    assert_eq!(owner, Some(people[0].id), "the marker is set");
}

/// The marker rides in the change log — undoing the filing that
/// created the user clears it with the run, and a later self fact makes a fresh owner
/// instead of attaching to the dead id.
#[tokio::test]
async fn undoing_the_owner_filing_clears_the_marker() {
    let tb = Testbed::new();
    // The first filing: a fact, no name — the placeholder owner and the marker.
    tb.models.answer_json(
        Role::QuickPass,
        self_reply(json!({ "name": null, "facts": ["likes tea"] })),
    );
    let id = tb.save_enriched_capture("I like tea").await;
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    let run = outcome.run.expect("the filing ran");
    let owner = letopis_engine::dream::pages::owner_item(&tb.deps())
        .await
        .unwrap()
        .expect("the marker is set");

    // Undo the filing: the user item and the marker go with it.
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run.run))
        .await
        .unwrap();
    // The marker key itself is gone: `owner_item` reads a dead
    // id as no owner even with the key left behind, so the key is what proves the undo
    // really cleared it.
    assert!(
        tb.store.kv_get(ME_OWNER_KEY).await.unwrap().is_none(),
        "the marker key itself is gone with the run"
    );
    assert!(
        letopis_engine::dream::pages::owner_item(&tb.deps())
            .await
            .unwrap()
            .is_none(),
        "the marker is cleared with the run"
    );

    // A new self fact: a fresh owner, not the dead id.
    tb.models.answer_json(
        Role::QuickPass,
        self_reply(json!({ "name": null, "facts": ["likes coffee"] })),
    );
    let id2 = tb.save_enriched_capture("I like coffee").await;
    QuickPass::new(tb.deps()).file(id2).await.unwrap();
    let fresh = letopis_engine::dream::pages::owner_item(&tb.deps())
        .await
        .unwrap()
        .expect("a fresh owner is marked");
    assert_ne!(fresh, owner, "a fresh owner, not the dead id");
}

/// A marker that points at a removed item — or that does not parse
/// at all — reads as no owner, with a warning; never a silent dead id.
#[tokio::test]
async fn a_dead_or_broken_owner_marker_reads_as_no_owner() {
    let tb = Testbed::new();
    let person = tb.seed(ItemKind::Person, "Someone").await;
    // Remove the person, then mark them.
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Remove {
        id: person,
        reason: "test fixture".to_string(),
    });
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": person.to_string() }))
        .await
        .unwrap();
    assert!(
        letopis_engine::dream::pages::owner_item(&tb.deps())
            .await
            .unwrap()
            .is_none(),
        "a removed owner is no owner"
    );
    // A marker that does not parse.
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": "not-an-id" }))
        .await
        .unwrap();
    assert!(
        letopis_engine::dream::pages::owner_item(&tb.deps())
            .await
            .unwrap()
            .is_none(),
        "a broken marker is no owner"
    );
}
