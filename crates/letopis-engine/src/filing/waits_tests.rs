//! Unit tests for the `waits_for` translation: a new item or an update that
//! waits for a numbered item becomes a [`Relation::WaitsFor`] link, and the item's
//! condition becomes the target's title when no condition text was given.

use super::tests::{capture, ctx, reply, stored};
use super::{FilingError, Known, to_change_set, to_change_set_with};
use crate::context::{NumberedItem, NumberedWaiting};
use letopis_core::change::{ChangeOp, ItemRef, Relation};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Provenance, Sensitivity};
use serde_json::json;

/// A numbered item as the context carries it.
fn numbered(id: ItemId, kind: ItemKind, title: &str) -> NumberedItem {
    NumberedItem {
        id,
        kind,
        title: title.to_string(),
        line: format!("[1] {kind} \"{title}\""),
    }
}

/// A new item with `waits_for`: the engine links it to the numbered item; the condition
/// the link gives is decided once, when the set is complete ([`crate::waits::record_met`])
/// — the engine writes no title here, so a condition the message gave stays.
#[test]
fn a_new_item_waits_for_a_numbered_item() {
    let mini_pc = ItemId::new();
    let ctx = ctx(vec![numbered(mini_pc, ItemKind::Note, "Mini PC")]);
    let message = capture("I'll finish the monitoring move when I get the mini PC");
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Finish the monitoring move", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "waits_for": 1,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set(&json, &ctx, &message, &Known::default()).unwrap();
    assert_eq!(set.ops.len(), 2);
    match &set.ops[0] {
        ChangeOp::Create { draft, .. } => {
            assert_eq!(draft.kind, ItemKind::Intention);
            assert_eq!(draft.title, "Finish the monitoring move");
            assert_eq!(
                draft.waiting_on, None,
                "the engine writes no title — the condition is decided when the set is complete"
            );
        }
        other => panic!("op 0 must be a create, got {other:?}"),
    }
    match &set.ops[1] {
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            assert_eq!(*from, ItemRef::New(0));
            assert_eq!(*to, ItemRef::Existing(mini_pc));
            assert_eq!(*relation, Relation::WaitsFor);
        }
        other => panic!("op 1 must be a link, got {other:?}"),
    }
    assert!(set.validate().is_ok());

    // A condition the message gives stands: the link never overwrites it.
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Finish the monitoring move", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": "money",
            "waits_for": 1,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set(&json, &ctx, &message, &Known::default()).unwrap();
    match &set.ops[0] {
        ChangeOp::Create { draft, .. } => {
            assert_eq!(draft.waiting_on.as_deref(), Some("money"));
        }
        other => panic!("op 0 must be a create, got {other:?}"),
    }
}

/// An update with only `waits_for`: the update is dropped as empty — the link is its
/// change — and the item is still counted as updated.
#[test]
fn an_update_waits_for_links_the_item() {
    let move_id = ItemId::new();
    let mini_pc = ItemId::new();
    let ctx = ctx(vec![
        numbered(move_id, ItemKind::Task, "Finish the monitoring move"),
        numbered(mini_pc, ItemKind::Note, "Mini PC"),
    ]);
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null, "price": null,
            "due": null, "waits_for": 2
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set(
        &json,
        &ctx,
        &capture("the move waits for the mini PC now"),
        &Known::default(),
    )
    .unwrap();
    assert_eq!(
        set.ops.len(),
        1,
        "only the link — the update is dropped as empty"
    );
    match &set.ops[0] {
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            assert_eq!(*from, ItemRef::Existing(move_id));
            assert_eq!(*to, ItemRef::Existing(mini_pc));
            assert_eq!(*relation, Relation::WaitsFor);
        }
        other => panic!("op 0 must be a link, got {other:?}"),
    }
    assert_eq!(
        summary.updated,
        vec!["Finish the monitoring move".to_string()]
    );
    assert!(set.validate().is_ok());
}

/// A waits-only update still raises from a `Sensitive`
/// message — the wait counts as the message changing the item, so the raise sees a
/// change and the update rides the link.
#[test]
fn an_update_that_only_waits_still_raises_from_a_sensitive_message() {
    let move_item = stored(ItemKind::Task, "Finish the monitoring move", "");
    let move_id = move_item.id;
    let mini_pc = ItemId::new();
    let ctx = ctx(vec![
        numbered(move_id, ItemKind::Task, "Finish the monitoring move"),
        numbered(mini_pc, ItemKind::Note, "Mini PC"),
    ]);
    let mut message = capture("the move waits for the mini PC now");
    message.input.sensitivity = Sensitivity::Sensitive;
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null, "price": null,
            "due": null, "waits_for": 2
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set_with(
        &json,
        &ctx,
        &message,
        &Known::default(),
        None,
        &[move_item],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 2, "the raise rides the update: {set:?}");
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, move_id);
            assert_eq!(
                patch.sensitivity,
                Some(Sensitivity::Sensitive),
                "the sensitive message raises the waiting item"
            );
        }
        other => panic!("op 0 must be an update, got {other:?}"),
    }
    match &set.ops[1] {
        ChangeOp::Link { relation, .. } => {
            assert_eq!(*relation, Relation::WaitsFor);
        }
        other => panic!("op 1 must be a link, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// The wait also counts for the provenance — an `Inferred`
/// item the message makes it wait gets the `Extracted` mark, as before the title moved
/// out of the patch.
#[test]
fn an_update_that_only_waits_marks_an_inferred_item() {
    let mut move_item = stored(ItemKind::Task, "Finish the monitoring move", "");
    move_item.provenance = Provenance::Inferred;
    let move_id = move_item.id;
    let mini_pc = ItemId::new();
    let ctx = ctx(vec![
        numbered(move_id, ItemKind::Task, "Finish the monitoring move"),
        numbered(mini_pc, ItemKind::Note, "Mini PC"),
    ]);
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null, "price": null,
            "due": null, "waits_for": 2
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set_with(
        &json,
        &ctx,
        &capture("the move waits for the mini PC now"),
        &Known::default(),
        None,
        &[move_item],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(
        set.ops.len(),
        2,
        "the provenance mark rides the update: {set:?}"
    );
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, move_id);
            assert_eq!(
                patch.provenance,
                Some(Provenance::Extracted),
                "the owner's words upgrade the provenance"
            );
        }
        other => panic!("op 0 must be an update, got {other:?}"),
    }
    match &set.ops[1] {
        ChangeOp::Link { relation, .. } => {
            assert_eq!(*relation, Relation::WaitsFor);
        }
        other => panic!("op 1 must be a link, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// A `met` number names the WAITING ON entry with that number: an item already in
/// the numbered list keeps its own number, so the shared number records exactly
/// that item — its condition cleared, the receipt's met list carrying it.
#[test]
fn a_met_with_a_shared_number_records_that_item() {
    let lens = ItemId::new();
    let mut context = ctx(vec![numbered(lens, ItemKind::Task, "New lens")]);
    context.waiting = vec![NumberedWaiting {
        id: lens,
        number: 1,
        title: "New lens".to_string(),
        waiting_on: "money".to_string(),
        dormant: false,
        line: "[1] \"New lens\" waits on: money".to_string(),
    }];
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [], "met": [1], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set(
        &json,
        &context,
        &capture("the money came"),
        &Known::default(),
    )
    .unwrap();
    match set.ops.as_slice() {
        [ChangeOp::Update { id, patch, .. }] => {
            assert_eq!(*id, lens, "the shared number records the waiting item");
            assert_eq!(patch.waiting_on, Some(None), "the condition is cleared");
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert_eq!(summary.met.len(), 1);
    assert_eq!(summary.met[0].title, "New lens");
    assert_eq!(summary.met[0].waiting_on, "money");
}

/// A `waits_for` number the list does not have is refused like every other number (R12,
/// R13: one repair attempt), and an item cannot wait for itself.
#[test]
fn a_bad_waits_for_number_is_refused() {
    let ctx = ctx(vec![numbered(ItemId::new(), ItemKind::Note, "Mini PC")]);
    let new_item = |number: usize| {
        reply(json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Finish the monitoring move", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "waits_for": number,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }))
    };
    let err = to_change_set(&new_item(9), &ctx, &capture("x"), &Known::default()).unwrap_err();
    assert!(matches!(err, FilingError::UnknownNumber(9)), "got {err:?}");
    let err = to_change_set(&new_item(0), &ctx, &capture("x"), &Known::default()).unwrap_err();
    assert!(matches!(err, FilingError::UnknownNumber(0)), "got {err:?}");

    let update = |number: usize| {
        reply(json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": 1, "status": null, "title": null, "details": null, "price": null,
                "due": null, "waits_for": number
            }],
            "preferences": [], "word_fixes": []
        }))
    };
    let err = to_change_set(&update(2), &ctx, &capture("x"), &Known::default()).unwrap_err();
    assert!(matches!(err, FilingError::UnknownNumber(2)), "got {err:?}");
    let err = to_change_set(&update(1), &ctx, &capture("x"), &Known::default()).unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "a self-wait is refused: got {err:?}"
    );
}
