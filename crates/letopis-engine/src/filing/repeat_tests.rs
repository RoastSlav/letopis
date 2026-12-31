//! The filing tests (dates that come back): the repeat rule the model reads
//! into a birthday, the About link to the person, the whole rule riding an update,
//! and the repairs a rule that cannot hold asks for (R13). The shared fixtures
//! live in [`super::tests`].

use super::tests::{capture, ctx, draft_at, reply, stored};
use super::*;
use crate::context::NumberedItem;
use letopis_core::change::{ChangeOp, ItemRef, Relation};
use letopis_core::item::ItemKind;
use letopis_core::repeat::{Repeat, RepeatRule, RepeatUnit};
use serde_json::json;

/// A birthday files as a repeating event dated on its next occurrence, about
/// the person — and the code links it to the person (About), so the person and
/// their dates stay together.
#[test]
fn a_birthday_files_as_a_repeating_event_about_the_person() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "event", "title": "Mira's birthday", "details": null,
            "person": "Mira", "project": null, "strength": null, "waiting_on": null,
            "due": "2027-03-12",
            "repeat": {"rule": "yearly", "lead_days": 14},
            "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("mira's birthday is on 12 March"),
        &Known::default(),
    )
    .unwrap();
    // The person first, then the event, then the About link.
    assert_eq!(set.ops.len(), 3);
    assert_eq!(draft_at(&set, 0).kind, ItemKind::Person);
    let event = draft_at(&set, 1);
    assert_eq!(event.kind, ItemKind::Event);
    assert_eq!(event.due, Some("2027-03-12".parse().unwrap()));
    assert_eq!(
        event.repeat,
        Some(Repeat {
            rule: RepeatRule::Yearly,
            end: None,
            lead_days: Some(14),
        }),
        "the rule the model read rides as it is"
    );
    match &set.ops[2] {
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            assert_eq!(*from, ItemRef::New(1), "the event links…");
            assert_eq!(*to, ItemRef::New(0), "…to the person");
            assert_eq!(*relation, Relation::About);
        }
        other => panic!("expected a link, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// An update turns a stored date into a recurring one — the whole rule
/// rides, and the item keeps its anchor.
#[test]
fn an_update_turns_a_stored_date_into_a_recurring_one() {
    let mut event = stored(ItemKind::Event, "Vignette", "");
    event.due = Some("2027-01-15".parse().unwrap());
    let event_id = event.id;
    let shown = vec![NumberedItem {
        id: event_id,
        kind: ItemKind::Event,
        title: event.title.clone(),
        line: "[1] event \"Vignette\"".to_string(),
    }];
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null,
            "price": null, "due": null,
            "repeat": {"rule": {"every": {"unit": "months", "n": 12}}}
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown),
        &capture("the vignette runs out each January"),
        &Known::default(),
        None,
        &[event],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, event_id);
            assert_eq!(
                patch.repeat,
                Some(Some(Repeat {
                    rule: RepeatRule::Every {
                        unit: RepeatUnit::Months,
                        n: 12
                    },
                    end: None,
                    lead_days: None,
                }))
            );
        }
        other => panic!("expected an update, got {other:?}"),
    }
    assert_eq!(summary.updated, vec!["Vignette".to_string()]);
}

/// A repeat the rule cannot hold is refused for a repair (R13): every-N
/// counting by 0, and a repeat without an anchor date.
#[test]
fn a_bad_repeat_asks_for_a_repair() {
    let base = |repeat: serde_json::Value, due: serde_json::Value| {
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "event", "title": "Insurance", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": due, "repeat": repeat, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        })
    };
    let zero = base(
        json!({"rule": {"every": {"unit": "days", "n": 0}}}),
        json!("2026-12-12"),
    );
    let err = to_change_set(
        &reply(zero),
        &ctx(Vec::new()),
        &capture("insurance every so often"),
        &Known::default(),
    )
    .unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "every 0 days: {err:?}"
    );
    let no_anchor = base(json!({"rule": "yearly"}), json!(null));
    let err = to_change_set(
        &reply(no_anchor),
        &ctx(Vec::new()),
        &capture("insurance every March"),
        &Known::default(),
    )
    .unwrap_err();
    assert!(matches!(err, FilingError::Invalid(_)), "no anchor: {err:?}");
}

/// An update that sets a recurring date on an item without an anchor date
/// asks for a repair — the store never refuses the whole set at apply time.
#[test]
fn an_update_repeat_without_an_anchor_is_refused() {
    let event = stored(ItemKind::Event, "Vignette", ""); // no due
    let shown = vec![NumberedItem {
        id: event.id,
        kind: ItemKind::Event,
        title: event.title.clone(),
        line: "[1] event \"Vignette\"".to_string(),
    }];
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null,
            "price": null, "due": null, "repeat": {"rule": "yearly"}
        }],
        "preferences": [], "word_fixes": []
    }));
    let err = to_change_set_with(
        &json,
        &ctx(shown),
        &capture("the vignette comes back every January"),
        &Known::default(),
        None,
        &[event],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "the repair names the missing anchor: {err:?}"
    );
}

/// An update can clear a repeat — `"repeat": "none"`
/// patches the rule away (`Some(None)`), and needs no anchor date.
#[test]
fn an_update_can_clear_a_repeat() {
    let mut event = stored(ItemKind::Event, "Vignette", "");
    event.due = None;
    event.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    let event_id = event.id;
    let shown = vec![NumberedItem {
        id: event_id,
        kind: ItemKind::Event,
        title: event.title.clone(),
        line: "[1] event \"Vignette\"".to_string(),
    }];
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": null, "details": null,
            "price": null, "due": null, "repeat": "none"
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &ctx(shown),
        &capture("no more yearly reminders for the vignette"),
        &Known::default(),
        None,
        &[event],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, event_id);
            assert_eq!(
                patch.repeat,
                Some(None),
                "\"none\" clears the rule, even without an anchor"
            );
        }
        other => panic!("expected an update, got {other:?}"),
    }
    assert_eq!(summary.updated, vec!["Vignette".to_string()]);
    assert!(set.validate().is_ok());
}

/// A repeat set by an update is checked before it is
/// pushed — an every-0 count or a lead over the cap asks for a repair (R13)
/// here, instead of the store refusing the whole set at apply time.
#[test]
fn an_update_repeat_that_cannot_hold_asks_for_a_repair() {
    let mut event = stored(ItemKind::Event, "Insurance", "");
    event.due = Some("2027-01-15".parse().unwrap());
    let event_id = event.id;
    let shown = vec![NumberedItem {
        id: event_id,
        kind: ItemKind::Event,
        title: event.title.clone(),
        line: "[1] event \"Insurance\"".to_string(),
    }];
    let update = |repeat: serde_json::Value| {
        reply(json!({
            "intent": "capture", "question": null, "items": [],
            "people": [], "projects": [],
            "updates": [{
                "item": 1, "status": null, "title": null, "details": null,
                "price": null, "due": null, "repeat": repeat
            }],
            "preferences": [], "word_fixes": []
        }))
    };
    let zero = update(json!({"rule": {"every": {"unit": "days", "n": 0}}}));
    let err = to_change_set_with(
        &zero,
        &ctx(shown.clone()),
        &capture("insurance every so often"),
        &Known::default(),
        None,
        &[event.clone()],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "every 0 days: {err:?}"
    );
    let long_lead = update(json!({"rule": "yearly", "lead_days": 400}));
    let err = to_change_set_with(
        &long_lead,
        &ctx(shown),
        &capture("insurance every March"),
        &Known::default(),
        None,
        &[event],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "a 400-day lead: {err:?}"
    );
}

/// Filing an intention that names a person links it
/// to them (For) — "an intention for the person" — so the ideas stay with the
/// person through structure, never through a fixed topic.
#[test]
fn an_intention_that_names_a_person_is_linked_for_them() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "intention", "title": "Matcha set for Mira", "details": null,
            "person": "Mira", "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("a matcha set for Mira"),
        &Known::default(),
    )
    .unwrap();
    // The person first, then the intention, then the For link.
    assert_eq!(set.ops.len(), 3);
    assert_eq!(draft_at(&set, 0).kind, ItemKind::Person);
    assert_eq!(draft_at(&set, 1).kind, ItemKind::Intention);
    match &set.ops[2] {
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            assert_eq!(*from, ItemRef::New(1), "the intention links…");
            assert_eq!(*to, ItemRef::New(0), "…to the person");
            assert_eq!(*relation, Relation::For);
        }
        other => panic!("expected a link, got {other:?}"),
    }
    assert!(set.validate().is_ok());
}

/// `"repeat": null` in an update leaves the rule alone —
/// only `"none"` clears it, so a null field changes nothing else about the
/// recurrence (the patch carries no repeat at all).
#[test]
fn a_null_repeat_in_an_update_leaves_the_rule_alone() {
    let mut event = stored(ItemKind::Event, "Vignette", "");
    event.due = Some("2027-01-15".parse().unwrap());
    event.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    let event_id = event.id;
    let shown = vec![NumberedItem {
        id: event_id,
        kind: ItemKind::Event,
        title: event.title.clone(),
        line: "[1] event \"Vignette\"".to_string(),
    }];
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [], "projects": [],
        "updates": [{
            "item": 1, "status": null, "title": "Vignette renewal", "details": null,
            "price": null, "due": null, "repeat": null
        }],
        "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set_with(
        &json,
        &ctx(shown),
        &capture("the vignette is still every January"),
        &Known::default(),
        None,
        &[event],
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(set.ops.len(), 1);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, event_id);
            assert_eq!(
                patch.repeat, None,
                "a null repeat changes nothing — only \"none\" clears"
            );
        }
        other => panic!("expected an update, got {other:?}"),
    }
}
