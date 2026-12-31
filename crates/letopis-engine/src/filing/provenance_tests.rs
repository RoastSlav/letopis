//! Filing tests for provenance: the model's `inferred` flag on a new item, and the
//! owner's words upgrading an inferred item. Fixtures live in [`super::tests`].

use super::tests::{capture, ctx, draft_at, reply, stored};
use super::*;
use letopis_core::capture::CaptureSource;
use letopis_core::change::{ChangeOp, ChangeSet};
use letopis_core::item::{ItemKind, Provenance};
use serde_json::json;

/// A one-item reply, with `extra` merged into the item.
fn one_item(extra: serde_json::Value) -> serde_json::Value {
    let mut item = json!({
        "kind": "note", "title": "Ivan likes jazz", "details": null,
        "person": null, "project": null, "strength": null, "waiting_on": null,
        "due": null, "url": null, "price": null, "topics": []
    });
    item.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({
        "intent": "capture", "question": null, "items": [item],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    })
}

/// `"inferred": true` files `Inferred`; a missing flag (an older reply) files `Extracted`.
#[test]
fn the_inferred_flag_sets_the_provenance() {
    let file = |value| {
        let (set, _) = to_change_set(
            &reply(value),
            &ctx(Vec::new()),
            &capture("hm"),
            &Known::default(),
        )
        .unwrap();
        draft_at(&set, 0).provenance
    };
    assert_eq!(
        file(one_item(json!({"inferred": true}))),
        Provenance::Inferred
    );
    assert_eq!(
        file(one_item(json!({"inferred": false}))),
        Provenance::Extracted
    );
    assert_eq!(file(one_item(json!({}))), Provenance::Extracted);
}

/// A flag that is not a boolean is an invalid reply (repair path), not a silent default.
#[test]
fn a_non_boolean_inferred_flag_is_an_invalid_reply() {
    let text = one_item(json!({"inferred": "yes"})).to_string();
    assert!(matches!(parse_filing(&text), Err(FilingError::Invalid(_))));
}

/// A one-item context and a filing reply that holds `body` (updates or verdicts).
fn touch(item: &letopis_core::item::Item, body: serde_json::Value) -> ChangeSet {
    touch_from(CaptureSource::Discord, item, body)
}

/// [`touch`], for a capture that came from `source`.
fn touch_from(
    source: CaptureSource,
    item: &letopis_core::item::Item,
    body: serde_json::Value,
) -> ChangeSet {
    let mut message = capture("yes, that is right");
    message.input.source = source;
    let shown = vec![crate::context::NumberedItem {
        id: item.id,
        kind: item.kind,
        title: item.title.clone(),
        line: format!("[1] {} \"{}\"", item.kind, item.title),
    }];
    let mut value = json!({
        "intent": "capture", "question": null, "items": [], "people": [],
        "projects": [], "preferences": [], "word_fixes": [], "updates": [], "verdicts": []
    });
    value
        .as_object_mut()
        .unwrap()
        .extend(body.as_object().unwrap().clone());
    to_change_set_with(
        &reply(value),
        &ctx(shown),
        &message,
        &Known::default(),
        None,
        std::slice::from_ref(item),
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap()
    .0
}

/// The patch of the one update in `set`.
fn only_patch(set: &ChangeSet) -> &letopis_core::change::ItemPatch {
    match set.ops.as_slice() {
        [ChangeOp::Update { patch, .. }] => patch,
        other => panic!("expected one update, got {other:?}"),
    }
}

/// An update on an inferred item says "the user said so": the patch sets `Extracted`.
/// On an extracted item the patch leaves the provenance alone.
#[test]
fn an_update_upgrades_an_inferred_item_only() {
    let update = json!({"updates": [{"item": 1, "details": "Likes bebop"}]});
    let mut inferred = stored(ItemKind::Note, "Ivan likes jazz", "");
    inferred.provenance = Provenance::Inferred;
    assert_eq!(
        only_patch(&touch(&inferred, update.clone())).provenance,
        Some(Provenance::Extracted)
    );
    let extracted = stored(ItemKind::Note, "Ivan likes jazz", "");
    assert_eq!(only_patch(&touch(&extracted, update)).provenance, None);
}

/// A `repeats` verdict on an inferred item is the user saying it again: `Extracted`.
#[test]
fn a_repeat_verdict_upgrades_an_inferred_item() {
    let mut inferred = stored(ItemKind::Note, "Ivan likes jazz", "");
    inferred.provenance = Provenance::Inferred;
    let verdict = json!({"verdicts": [{
        "item": 1, "verdict": "repeats", "details": null, "price": null
    }]});
    assert_eq!(
        only_patch(&touch(&inferred, verdict.clone())).provenance,
        Some(Provenance::Extracted)
    );
    let extracted = stored(ItemKind::Note, "Ivan likes jazz", "");
    assert_eq!(only_patch(&touch(&extracted, verdict)).provenance, None);
}

/// A new item from `source` with the model's `inferred` flag set as given.
fn file_from(source: CaptureSource, inferred: bool) -> Provenance {
    let mut message = capture("the owner prefers jazz");
    message.input.source = source;
    let (set, _) = to_change_set(
        &reply(one_item(json!({"inferred": inferred}))),
        &ctx(Vec::new()),
        &message,
        &Known::default(),
    )
    .unwrap();
    draft_at(&set, 0).provenance
}

/// An assistant's note files `Inferred` whatever the model says; the user's own words through
/// the API behave like Discord.
#[test]
fn an_assistant_note_files_inferred_and_an_api_capture_does_not() {
    assert_eq!(
        file_from(CaptureSource::ApiNote, false),
        Provenance::Inferred
    );
    assert_eq!(file_from(CaptureSource::Api, false), Provenance::Extracted);
    assert_eq!(file_from(CaptureSource::Api, true), Provenance::Inferred);
}

/// An assistant's note touching an `Inferred` item (update or `repeats`) leaves it
/// `Inferred`; an `Api` capture upgrades it like Discord does.
#[test]
fn an_assistant_note_never_upgrades_an_inferred_item() {
    let update = json!({"updates": [{"item": 1, "details": "Likes bebop"}]});
    let repeat = json!({"verdicts": [{
        "item": 1, "verdict": "repeats", "details": null, "price": null
    }]});
    let mut inferred = stored(ItemKind::Note, "Ivan likes jazz", "");
    inferred.provenance = Provenance::Inferred;
    for body in [update, repeat] {
        let note = touch_from(CaptureSource::ApiNote, &inferred, body.clone());
        assert_eq!(only_patch(&note).provenance, None, "{body}");
        let api = touch_from(CaptureSource::Api, &inferred, body.clone());
        assert_eq!(
            only_patch(&api).provenance,
            Some(Provenance::Extracted),
            "{body}"
        );
    }
}
