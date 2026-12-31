//! The bought → Thing filing: the `acquired` verdict files a Thing for what
//! the user has, links it `Replaces` the closed want, and undoes whole; a directly
//! filed Thing keeps its specs; a Thing that is lent or broken changes status, never
//! ends. All with fake models — never a real model call.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::{Relation, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::model::Role;
use letopis_core::ports::{ItemQuery, ItemRead};
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::undo::Undoer;
use letopis_testkit::filing::FilingReply;
use serde_json::{Value, json};

/// A reply that files nothing new and carries only the given verdicts.
fn verdict_reply(verdicts: Value) -> Value {
    FilingReply::new("capture")
        .verdicts(verdicts)
        .met(json!([]))
        .build()
}

/// Intention "Roseberry Pi 5" + verdict `acquired` — a Thing exists,
/// a `Replaces` link to the intention, the intention `Achieved` with a dated line, no
/// new intention; undo restores the intention to Open and removes the Thing.
#[tokio::test]
async fn acquired_files_a_thing_and_closes_the_want() {
    let tb = Testbed::new();
    let pi = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {
                "item": 1, "verdict": "acquired",
                "details": "it runs the monitoring", "price": null, "url": null,
                "title": null, "acquired": null
            }
        ])),
    );
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5, it runs the monitoring")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    // The Thing exists, the want is achieved, nothing new was filed. The closed want
    // needs `include_closed` to be listed at all.
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 2, "the want and the Thing, nothing new");
    let thing = items
        .iter()
        .find(|item| item.kind == ItemKind::Thing)
        .expect("the Thing was filed");
    assert_eq!(thing.title, "Roseberry Pi 5");
    assert_eq!(thing.status, ItemStatus::Owned, "a Thing starts owned");
    assert_eq!(
        thing.body, "it runs the monitoring",
        "the specs in the body"
    );
    assert_eq!(
        thing.acquired,
        Some("2026-12-08".parse().unwrap()),
        "the capture's local date when the message states none"
    );
    let want = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(want.status, ItemStatus::Achieved, "the want is fulfilled");
    assert!(
        want.body.contains("it runs the monitoring (2026-12-08)"),
        "the dated line: {}",
        want.body
    );
    // The Thing Replaces the want.
    let links = tb.store.links(thing.id).await.unwrap();
    assert!(
        links.contains(&letopis_core::ports::LinkInfo {
            relation: Relation::Replaces,
            from: thing.id,
            to: pi,
        }),
        "the Thing Replaces the want: {links:?}"
    );
    // The receipt says both sides.
    assert!(
        outcome
            .summary
            .created
            .iter()
            .any(|(kind, title)| *kind == ItemKind::Thing && title == "Roseberry Pi 5"),
        "the receipt lists the new Thing: {:?}",
        outcome.summary.created
    );
    assert!(
        outcome
            .summary
            .closed
            .iter()
            .any(|line| line.contains("Roseberry Pi 5") && line.contains("achieved")),
        "the receipt says the want closed: {:?}",
        outcome.summary.closed
    );

    // Undo: one logged run back — the want is Open again, the Thing removed.
    let run = outcome.run.expect("the filing applied");
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run.run))
        .await
        .unwrap();
    let want = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(want.status, ItemStatus::Open, "undo restores the want");
    assert_eq!(want.body, "", "the before-image is back");
    let thing = tb.store.item(thing.id).await.unwrap().expect("the item");
    assert_eq!(thing.status, ItemStatus::Removed, "the Thing is removed");
    let links = tb.store.links(pi).await.unwrap();
    assert!(links.is_empty(), "the Replaces link is gone: {links:?}");
}

/// An `acquired` verdict can carry the thing's status: "the helping
/// hands broke one arm" — the filed Thing is `broken`, and the want still closes as
/// achieved.
#[tokio::test]
async fn an_acquired_verdict_with_a_broken_status_files_a_broken_thing() {
    let tb = Testbed::new();
    let hands = tb.seed(ItemKind::Intention, "Helping hands").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "acquired", "details": "one arm is broken",
             "price": null, "url": null, "title": null, "acquired": null,
             "status": "broken"}
        ])),
    );
    let id = tb
        .save_enriched_capture("I got the helping hands, one arm is broken")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let thing = items
        .iter()
        .find(|item| item.kind == ItemKind::Thing)
        .expect("the Thing was filed");
    assert_eq!(
        thing.status,
        ItemStatus::Broken,
        "the filed thing is broken"
    );
    assert_eq!(
        thing.body, "one arm is broken",
        "the details ride in the body"
    );
    let want = tb.store.item(hands).await.unwrap().expect("the want");
    assert_eq!(
        want.status,
        ItemStatus::Achieved,
        "the want still closes achieved"
    );
}

/// A status an acquired thing cannot carry is ignored and logged (like
/// a `changes` verdict's ignored status): `sold` on an `acquired`
/// verdict leaves the filed Thing owned — a log line, never a receipt warning.
#[tokio::test]
async fn a_sold_status_on_an_acquired_verdict_is_ignored() {
    let tb = Testbed::new();
    let pi = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "acquired", "details": null, "price": null,
             "url": null, "title": null, "acquired": null, "status": "sold"}
        ])),
    );
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let thing = items
        .iter()
        .find(|item| item.kind == ItemKind::Thing)
        .expect("the Thing was filed");
    assert_eq!(thing.status, ItemStatus::Owned, "the status is ignored");
    assert!(
        outcome.summary.warnings.is_empty(),
        "the ignored status is a log line, not a receipt warning: {:?}",
        outcome.summary.warnings
    );
    let want = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(want.status, ItemStatus::Achieved, "the want still closes");
}

/// A fake-model reply filing a Thing with specs in the body is stored
/// as a Thing — the kind the prompt's list gained, validated like any other: owned
/// status, specs in the body, the price as written, and the capture's
/// local date as its acquisition date.
#[tokio::test]
async fn a_thing_filed_directly_keeps_its_specs() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "thing", "title": "RTX 4070", "details": "12 GB VRAM, in the main PC",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": "400 €", "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("my PC has an RTX 4070 12 GB, it cost 400 €")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(items.len(), 1, "one Thing, nothing else");
    assert_eq!(items[0].kind, ItemKind::Thing);
    assert_eq!(items[0].title, "RTX 4070");
    assert_eq!(items[0].status, ItemStatus::Owned, "a Thing starts owned");
    assert_eq!(items[0].body, "12 GB VRAM, in the main PC");
    assert_eq!(items[0].price.as_deref(), Some("400 €"));
    assert_eq!(
        items[0].acquired,
        Some("2026-12-08".parse().unwrap()),
        "a directly-filed Thing is acquired on the capture's local date"
    );
}

/// The verdicts' date rule applies to `acquired` too: a message said before the item's
/// last change is older news — kept with a warning, no Thing filed, the want untouched.
#[tokio::test]
async fn an_older_acquired_message_never_files_a_thing() {
    let tb = Testbed::new();
    let pi = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    // The item is stored at the clock's 2026-12-08; the message was said in November.
    tb.clock.set("2026-11-01T08:00:00Z".parse().unwrap());
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "acquired", "details": null, "price": null,
             "url": null, "title": null, "acquired": null}
        ])),
    );

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let want = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(want.status, ItemStatus::Open, "the want is untouched");
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 1, "no Thing was filed");
    assert!(
        outcome
            .summary
            .warnings
            .iter()
            .any(|warning| warning.contains("older than its last change")),
        "the receipt warns: {:?}",
        outcome.summary.warnings
    );
}

/// A Thing that is lent is a `changes` verdict to status
/// `lent` — never `ends`, which would close it as gone: the user still has it. Who it
/// was lent to rides in the details (the dated line), never the `person` field.
#[tokio::test]
async fn a_lent_thing_changes_status_and_never_ends() {
    let tb = Testbed::new();
    let printer = tb
        .seed_with_body(ItemKind::Thing, "Laser printer", "bought last winter")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "lent it to Ivan for a week",
             "price": null, "url": null, "title": null, "acquired": null, "status": "lent"}
        ])),
    );
    let id = tb
        .save_enriched_capture("I lent the laser printer to Ivan for a week")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(printer).await.unwrap().expect("the thing");
    assert_eq!(item.status, ItemStatus::Lent, "lent, not gone");
    assert_ne!(item.status, ItemStatus::Gone);
    assert_eq!(
        item.body, "lent it to Ivan for a week\nearlier: bought last winter (2026-12-08)",
        "the new text stands, the old value kept as a dated earlier line"
    );
    assert_eq!(item.person, None, "who it went to is not a person field");
}

/// An invalid status on a `changes` verdict is ignored and logged (an
/// internal filing note, never a receipt line) — the item keeps its status, and the rest
/// of the verdict still applies.
#[tokio::test]
async fn an_invalid_thing_status_is_ignored_and_the_rest_applies() {
    let tb = Testbed::new();
    let printer = tb.seed(ItemKind::Thing, "Laser printer").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "it flies away", "price": null,
             "url": null, "title": null, "acquired": null, "status": "flying"}
        ])),
    );
    let id = tb
        .save_enriched_capture("the laser printer flies away")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(printer).await.unwrap().expect("the thing");
    assert_eq!(item.status, ItemStatus::Owned, "the status is untouched");
    assert_eq!(item.body, "it flies away", "the details still apply");
    assert!(
        outcome.summary.warnings.is_empty(),
        "the ignored status is a log line, not a receipt warning: {:?}",
        outcome.summary.warnings
    );
}

/// The `status` field rides only on a Thing's `changes`: on any other kind it is
/// ignored and logged, and the item keeps its status.
#[tokio::test]
async fn a_status_on_a_non_thing_is_ignored_and_logged() {
    let tb = Testbed::new();
    let pi = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "still wanted", "price": null,
             "url": null, "title": null, "acquired": null, "status": "lent"}
        ])),
    );
    let id = tb
        .save_enriched_capture("still want the Roseberry Pi 5")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(item.status, ItemStatus::Open, "the status is untouched");
    assert_eq!(item.body, "still wanted", "the details still apply");
    assert!(
        outcome.summary.warnings.is_empty(),
        "the ignored status is a log line, not a receipt warning: {:?}",
        outcome.summary.warnings
    );
}

/// `removed` is the undo/history status, never one a message sets: a
/// `changes` verdict carrying `"status": "removed"` is refused and logged — the Thing keeps its status instead of being silently deleted.
#[tokio::test]
async fn a_removed_status_on_a_thing_is_refused_and_logged() {
    let tb = Testbed::new();
    let printer = tb.seed(ItemKind::Thing, "Laser printer").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "changes", "details": "moved to the shelf", "price": null,
             "url": null, "title": null, "acquired": null, "status": "removed"}
        ])),
    );
    let id = tb
        .save_enriched_capture("the laser printer moved to the shelf")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(printer).await.unwrap().expect("the thing");
    assert_eq!(
        item.status,
        ItemStatus::Owned,
        "removed is refused: the Thing keeps its status"
    );
    assert_eq!(item.body, "moved to the shelf", "the details still apply");
    assert!(
        outcome.summary.warnings.is_empty(),
        "the refused status is a log line, not a receipt warning: {:?}",
        outcome.summary.warnings
    );
}

/// An intention and a task for the same object, both given `acquired`:
/// one Thing, two `Replaces` links, both candidates closed — the second verdict reuses
/// the Thing the first created instead of filing a second one.
#[tokio::test]
async fn two_acquired_verdicts_for_one_object_share_a_single_thing() {
    let tb = Testbed::new();
    let pi_intention = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    let pi_task = tb.seed(ItemKind::Task, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::QuickPass,
        verdict_reply(json!([
            {"item": 1, "verdict": "acquired", "details": null, "price": null,
             "url": null, "title": null, "acquired": null},
            {"item": 2, "verdict": "acquired", "details": null, "price": null,
             "url": null, "title": null, "acquired": null}
        ])),
    );
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let things: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Thing)
        .collect();
    assert_eq!(things.len(), 1, "one Thing for the object, not two");
    let links = tb.store.links(things[0].id).await.unwrap();
    let replaces = links
        .iter()
        .filter(|link| link.relation == Relation::Replaces && link.from == things[0].id)
        .count();
    assert_eq!(replaces, 2, "the one Thing replaces both candidates");
    let intention = tb
        .store
        .item(pi_intention)
        .await
        .unwrap()
        .expect("the intention");
    let task = tb.store.item(pi_task).await.unwrap().expect("the task");
    assert_eq!(
        intention.status,
        ItemStatus::Achieved,
        "the intention closed fulfilled"
    );
    assert_eq!(task.status, ItemStatus::Done, "the task closed fulfilled");
}

/// An `acquired` verdict beside an `items` entry of kind `thing` with
/// the same title: one Thing — the verdict reuses the directly-filed Thing (keeping its
/// specs) and closes the want, instead of filing a second Thing.
#[tokio::test]
async fn acquired_reuses_a_directly_filed_thing() {
    let tb = Testbed::new();
    let pi = tb.seed(ItemKind::Intention, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "thing", "title": "Roseberry Pi 5",
                "details": "8 GB, runs the monitoring",
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [],
            "verdicts": [
                {"item": 1, "verdict": "acquired", "details": null, "price": null,
                 "url": null, "title": null, "acquired": null}
            ],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5, it runs the monitoring")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let things: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Thing)
        .collect();
    assert_eq!(things.len(), 1, "one Thing, not two");
    assert_eq!(
        things[0].body, "8 GB, runs the monitoring",
        "the directly-filed Thing keeps its specs"
    );
    let want = tb.store.item(pi).await.unwrap().expect("the want");
    assert_eq!(want.status, ItemStatus::Achieved, "the want closed");
    let links = tb.store.links(things[0].id).await.unwrap();
    assert!(
        links
            .iter()
            .any(|link| link.relation == Relation::Replaces && link.to == pi),
        "the Thing replaces the want: {links:?}"
    );
}

/// An `items` thing plus an `acquired` verdict with status `broken` for the same title:
/// the reused Thing takes the verdict's status — one Thing, status broken, and
/// the want still closes as achieved.
#[tokio::test]
async fn a_reused_thing_takes_the_verdicts_broken_status() {
    let tb = Testbed::new();
    let lamp = tb.seed(ItemKind::Intention, "Desk lamp").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "thing", "title": "Desk lamp", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [],
            "verdicts": [
                {"item": 1, "verdict": "acquired", "details": null, "price": null,
                 "url": null, "title": "Desk lamp", "acquired": null, "status": "broken"}
            ],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("I already have the desk lamp, one arm is broken")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let things: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Thing)
        .collect();
    assert_eq!(things.len(), 1, "one Thing, reused");
    assert_eq!(
        things[0].status,
        ItemStatus::Broken,
        "the verdict's status lands on the reused Thing"
    );
    let want = tb.store.item(lamp).await.unwrap().expect("the want");
    assert_eq!(
        want.status,
        ItemStatus::Achieved,
        "the want closed fulfilled"
    );
}

/// Two `acquired` verdicts filing the same title with different statuses: the second
/// one reuses the Thing and its different status is refused — the status the filing
/// already gave it stands.
#[tokio::test]
async fn a_reused_thing_keeps_the_status_it_already_carries() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Intention, "Desk lamp").await;
    tb.seed(ItemKind::Intention, "Reading lamp").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [
                {"item": 1, "verdict": "acquired", "details": null, "price": null,
                 "url": null, "title": "Desk lamp", "acquired": null, "status": "broken"},
                {"item": 2, "verdict": "acquired", "details": null, "price": null,
                 "url": null, "title": "Desk lamp", "acquired": null, "status": "lent"}
            ],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("I have the desk lamp and the reading lamp, one is broken")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let things: Vec<_> = items
        .iter()
        .filter(|item| item.kind == ItemKind::Thing)
        .collect();
    assert_eq!(things.len(), 1, "one Thing, reused");
    assert_eq!(
        things[0].status,
        ItemStatus::Broken,
        "the status the filing already gave it stands"
    );
}
