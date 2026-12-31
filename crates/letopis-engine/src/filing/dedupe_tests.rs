//! The filing tests: a new item that is the same thing as a live
//! numbered item — same kind, same title after trimming and case folding — is not
//! created: it updates the stored item, or is dropped when the filing already
//! changed it. The shared fixtures live in [`super::tests`].

use super::tests::{capture, ctx, draft_at, reply, stored};
use super::*;
use crate::context::NumberedItem;
use letopis_core::change::ChangeOp;
use letopis_core::item::{Item, ItemKind, ItemStatus};
use serde_json::json;

/// The numbered-list entry for `item`, for the dedupe tests.
fn shown_of(item: &Item) -> Vec<NumberedItem> {
    vec![NumberedItem {
        id: item.id,
        kind: item.kind,
        title: item.title.clone(),
        line: format!("[1] {} \"{}\"", item.kind, item.title),
    }]
}

/// A create of the same thing as a stored item this filing also
/// updates — exactly one change to the stored item (the update stands, the first
/// change) and no new item.
#[test]
fn a_duplicate_create_and_update_make_exactly_one_change() {
    let kitchen = stored(
        ItemKind::Intention,
        "Set up the kitchen",
        "paused until 2028",
    );
    let kitchen_id = kitchen.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Set up the kitchen", "details": "new details",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": "done", "title": null, "details": null,
            "price": null, "due": null
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&kitchen)),
        &capture("kitchen stuff later"),
        &Known::default(),
        None,
        &[kitchen],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "exactly one change: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, kitchen_id);
            assert_eq!(
                patch.status,
                Some(ItemStatus::Achieved),
                "the update stands, the duplicate create is dropped"
            );
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(summary.created.is_empty(), "no new item");
    assert!(set.validate().is_ok());
}

/// A new item with the same title and kind as an untouched stored item — matched
/// after trimming and case folding — becomes an update carrying its details, not a
/// second item.
#[test]
fn a_duplicate_create_updates_the_untouched_stored_item() {
    let kitchen = stored(ItemKind::Intention, "Set up the kitchen", "");
    let kitchen_id = kitchen.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "  Set Up The Kitchen  ", "details": "counters in oak",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&kitchen)),
        &capture("kitchen stuff later"),
        &Known::default(),
        None,
        &[kitchen],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "one update, no create: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, kitchen_id);
            assert_eq!(patch.body.as_deref(), Some("counters in oak"));
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(summary.created.is_empty(), "no new item");
    assert_eq!(summary.updated, vec!["Set up the kitchen".to_string()]);
    assert!(set.validate().is_ok());
}

/// A duplicate that carries a time of day puts it on the stored item: "landlord meeting
/// Friday at 10" filed again keeps the 10:00, and the date the stored item already has
/// stands when the new item names no day.
#[test]
fn a_duplicate_carrying_a_time_sets_it() {
    let mut meeting = stored(ItemKind::Event, "Landlord meeting", "");
    meeting.due = Some("2026-12-18".parse().unwrap());
    let meeting_id = meeting.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "event", "title": "Landlord meeting", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "due_time": "10:00", "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set_with(
        &json,
        &ctx(shown_of(&meeting)),
        &capture("landlord meeting at 10"),
        &Known::default(),
        None,
        &[meeting],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "one update, no create: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, meeting_id);
            assert_eq!(
                patch.due_time,
                Some(Some("10:00".parse().unwrap())),
                "the time of day rides onto the stored item"
            );
            assert_eq!(patch.due, None, "the stored date stands");
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// The same title with a different kind is left alone — it still creates; telling
/// the two apart is the check step's job.
#[test]
fn a_same_title_with_a_different_kind_still_creates() {
    let kitchen = stored(ItemKind::Intention, "Set up the kitchen", "");
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "note", "title": "Set up the kitchen", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&kitchen)),
        &capture("kitchen stuff later"),
        &Known::default(),
        None,
        &[kitchen],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1);
    assert_eq!(draft_at(&set, 0).kind, ItemKind::Note);
    assert_eq!(
        summary.created,
        vec![(ItemKind::Note, "Set up the kitchen".to_string())]
    );
}

/// Only a **live** item matches — a new task whose namesake is done
/// creates beside it; the done item takes no change (and is not patched, so the
/// owner's new task is not lost onto a closed item).
#[test]
fn a_duplicate_of_a_done_item_creates_a_new_item() {
    let mut done = stored(ItemKind::Task, "Buy milk", "");
    done.status = ItemStatus::Done;
    let done_id = done.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Buy milk", "details": null,
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&done)),
        &capture("buy milk"),
        &Known::default(),
        None,
        &[done],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    // One op, and it is the create — the done item is untouched.
    assert_eq!(set.ops.len(), 1, "the new item creates: {:#?}", set.ops);
    assert_eq!(draft_at(&set, 0).title, "Buy milk");
    assert!(
        !set.ops
            .iter()
            .any(|op| matches!(op, ChangeOp::Update { id, .. } if *id == done_id)),
        "the done item takes no change"
    );
    assert_eq!(
        summary.created,
        vec![(ItemKind::Task, "Buy milk".to_string())]
    );
}

/// A duplicate create plus an `ends` verdict on the matched item — the
/// verdict stands (the item is closed), the duplicate is dropped, and no receipt
/// warning is raised.
#[test]
fn an_ends_verdict_stands_over_a_duplicate_create() {
    let kitchen = stored(
        ItemKind::Intention,
        "Set up the kitchen",
        "paused until 2028",
    );
    let kitchen_id = kitchen.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Set up the kitchen", "details": "new details",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": [],
        "verdicts": [{"item": 1, "verdict": "ends", "details": null, "price": null}]
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&kitchen)),
        &capture("scrap the kitchen setup"),
        &Known::default(),
        None,
        &[kitchen],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "the verdict's close only: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, kitchen_id);
            assert_eq!(
                patch.status,
                Some(ItemStatus::Dropped),
                "the verdict stands"
            );
        }
        other => panic!("expected the verdict's update, got {other:?}"),
    }
    assert!(summary.created.is_empty(), "no new item");
    assert!(
        summary.warnings.is_empty(),
        "no receipt warning: {:?}",
        summary.warnings
    );
    assert!(set.validate().is_ok());
}

/// A duplicate create plus an `unrelated` verdict on the matched item —
/// the verdict changes nothing, so the duplicate's details become the update, and no
/// receipt warning is raised.
#[test]
fn an_unrelated_verdict_leaves_the_duplicate_to_become_the_update() {
    let kitchen = stored(ItemKind::Intention, "Set up the kitchen", "");
    let kitchen_id = kitchen.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Set up the kitchen", "details": "counters in oak",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": [],
        "verdicts": [{"item": 1, "verdict": "unrelated", "details": null, "price": null}]
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown_of(&kitchen)),
        &capture("kitchen stuff later"),
        &Known::default(),
        None,
        &[kitchen],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(
        set.ops.len(),
        1,
        "the duplicate became the update: {:#?}",
        set.ops
    );
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, kitchen_id);
            assert_eq!(patch.body.as_deref(), Some("counters in oak"));
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(summary.created.is_empty(), "no new item");
    assert!(
        summary.warnings.is_empty(),
        "no receipt warning: {:?}",
        summary.warnings
    );
    assert_eq!(summary.updated, vec!["Set up the kitchen".to_string()]);
    assert!(set.validate().is_ok());
}

/// A converted duplicate carries its fields over — details become the
/// body, and the due date, price and url (shown in the message, R12) are set on the
/// stored item.
#[test]
fn a_converted_duplicate_carries_due_price_and_url_over() {
    let mut lamp = stored(ItemKind::Note, "Desk lamp", "");
    lamp.due = Some("2026-12-20".parse().unwrap());
    lamp.price = Some("12 лв".to_string());
    lamp.url = Some("https://old.example/lamp".to_string());
    let lamp_id = lamp.id;
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "note", "title": "Desk lamp", "details": "the warm one, dimmable",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": "2026-12-24", "url": "https://shop.example/lamp", "price": "24 лв",
            "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set_with(
        &json,
        &ctx(shown_of(&lamp)),
        &capture("the desk lamp at https://shop.example/lamp"),
        &Known::default(),
        None,
        &[lamp],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "one update: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, lamp_id);
            assert_eq!(patch.body.as_deref(), Some("the warm one, dimmable"));
            assert_eq!(
                patch.due,
                Some(Some("2026-12-24".parse().unwrap())),
                "the due date carries over"
            );
            assert_eq!(
                patch.price,
                Some(Some("24 лв".to_string())),
                "the price carries over"
            );
            assert_eq!(
                patch.url,
                Some(Some("https://shop.example/lamp".to_string())),
                "the shown url carries over"
            );
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// Absent fields change nothing — a duplicate with only details leaves
/// the stored item's existing due, price and url alone (the patch carries `None`,
/// never a clear).
#[test]
fn absent_fields_do_not_clear_the_stored_items_values() {
    let mut lamp = stored(ItemKind::Note, "Desk lamp", "");
    lamp.due = Some("2026-12-20".parse().unwrap());
    lamp.price = Some("12 лв".to_string());
    lamp.url = Some("https://old.example/lamp".to_string());
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "note", "title": "Desk lamp", "details": "the warm one",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set_with(
        &json,
        &ctx(shown_of(&lamp)),
        &capture("the desk lamp is warm and dimmable"),
        &Known::default(),
        None,
        &[lamp],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1, "one update: {:#?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { patch, .. } => {
            assert_eq!(patch.body.as_deref(), Some("the warm one"));
            assert_eq!(patch.due, None, "the due is left alone");
            assert_eq!(patch.price, None, "the price is left alone");
            assert_eq!(patch.url, None, "the url is left alone");
            assert_eq!(patch.waiting_on, None, "the condition is left alone");
        }
        other => panic!("expected one update, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}
