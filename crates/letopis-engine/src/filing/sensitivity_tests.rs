//! Filing tests for the `sensitive` flag: the model can only raise an item's
//! sensitivity; the capture's own level stays. Fixtures live in [`super::tests`].

use super::tests::{capture, ctx, draft_at, reply, stored};
use super::*;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch};
use letopis_core::item::{Item, ItemKind, Sensitivity};
use serde_json::json;

/// A reply with the given `items`, `people`, `self`, `updates` and `verdicts` parts.
fn body(parts: serde_json::Value) -> serde_json::Value {
    let mut value = json!({
        "intent": "capture", "question": null, "items": [], "people": [],
        "projects": [], "preferences": [], "word_fixes": [], "updates": [], "verdicts": []
    });
    value
        .as_object_mut()
        .unwrap()
        .extend(parts.as_object().unwrap().clone());
    value
}

/// A one-note `items` part, with `extra` merged into the item.
fn note(extra: serde_json::Value) -> serde_json::Value {
    let mut item = json!({
        "kind": "note", "title": "Blood pressure", "details": null,
        "person": null, "project": null, "strength": null, "waiting_on": null,
        "due": null, "url": null, "price": null, "topics": []
    });
    item.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({ "items": [item] })
}

/// File `value` against one stored `item` (number 1) and the known `people`.
fn file(value: serde_json::Value, item: &Item, people: Vec<Item>, level: Sensitivity) -> ChangeSet {
    file_with_summary(value, item, people, level).0
}

/// [`file`], with the summary the receipt reads.
fn file_with_summary(
    value: serde_json::Value,
    item: &Item,
    people: Vec<Item>,
    level: Sensitivity,
) -> (ChangeSet, Summary) {
    let shown = vec![crate::context::NumberedItem {
        id: item.id,
        kind: item.kind,
        title: item.title.clone(),
        line: format!("[1] {} \"{}\"", item.kind, item.title),
    }];
    let mut message = capture("my blood pressure is high");
    message.input.sensitivity = level;
    to_change_set_with(
        &reply(body(value)),
        &ctx(shown),
        &message,
        &Known::new(people),
        None,
        std::slice::from_ref(item),
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap()
}

/// The sensitivity the first created draft of `set` carries.
fn first_draft(set: &ChangeSet) -> Sensitivity {
    draft_at(set, 0).sensitivity
}

/// The patch of the only update in `set`.
fn only_patch(set: &ChangeSet) -> &ItemPatch {
    match set.ops.as_slice() {
        [ChangeOp::Update { patch, .. }] => patch,
        other => panic!("expected one update, got {other:?}"),
    }
}

/// A new item with `"sensitive": true` is filed `Sensitive`; without the flag it takes the
/// capture's level, and a flag of false never lowers a sensitive capture.
#[test]
fn a_flagged_new_item_is_filed_sensitive() {
    let other = stored(ItemKind::Task, "Call the dentist", "");
    let make = |extra, level| first_draft(&file(note(extra), &other, Vec::new(), level));
    assert_eq!(
        make(json!({"sensitive": true}), Sensitivity::Normal),
        Sensitivity::Sensitive
    );
    assert_eq!(make(json!({}), Sensitivity::Normal), Sensitivity::Normal);
    assert_eq!(
        make(json!({"sensitive": false}), Sensitivity::Normal),
        Sensitivity::Normal
    );
    assert_eq!(
        make(json!({"sensitive": false}), Sensitivity::Sensitive),
        Sensitivity::Sensitive
    );
}

/// An update with `"sensitive": true` raises a Normal item; `false` on a Sensitive item
/// leaves it alone (the patch never lowers).
#[test]
fn an_update_can_raise_but_never_lower() {
    let normal = stored(ItemKind::Note, "Blood pressure", "");
    let raised = file(
        json!({"updates": [{"item": 1, "details": "High", "sensitive": true}]}),
        &normal,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(
        only_patch(&raised).sensitivity,
        Some(Sensitivity::Sensitive)
    );

    let mut sensitive = stored(ItemKind::Note, "Blood pressure", "");
    sensitive.sensitivity = Sensitivity::Sensitive;
    let kept = file(
        json!({"updates": [{"item": 1, "details": "High", "sensitive": false}]}),
        &sensitive,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&kept).sensitivity, None);
    // A flag on an already Sensitive item writes nothing either.
    let flagged = file(
        json!({"updates": [{"item": 1, "status": "done", "sensitive": true}]}),
        &sensitive,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&flagged).sensitivity, None);
    // A flag alone is still an update.
    let alone = file(
        json!({"updates": [{"item": 1, "sensitive": true}]}),
        &normal,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&alone).sensitivity, Some(Sensitivity::Sensitive));
}

/// A person with `"sensitive": true` is created sensitive, and a known person is raised
/// even when no fact is new.
#[test]
fn a_flagged_person_is_raised() {
    let other = stored(ItemKind::Task, "Call the dentist", "");
    let new = file(
        json!({"people": [{"name": "Ivan", "facts": ["Has diabetes"], "sensitive": true}]}),
        &other,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(first_draft(&new), Sensitivity::Sensitive);

    let ivan = stored(ItemKind::Person, "Ivan", "Has diabetes");
    let known = file(
        json!({"people": [{"name": "Ivan", "facts": ["Has diabetes"], "sensitive": true}]}),
        &other,
        vec![ivan.clone()],
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&known).sensitivity, Some(Sensitivity::Sensitive));
    let plain = file(
        json!({"people": [{"name": "Ivan", "facts": ["Size 42"]}]}),
        &other,
        vec![ivan],
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&plain).sensitivity, None);
}

/// The me page's facts: a flagged `self` block files `Sensitive` notes.
#[test]
fn a_flagged_self_fact_is_a_sensitive_note() {
    let other = stored(ItemKind::Task, "Call the dentist", "");
    let set = file(
        json!({"self": {"name": "Rosen", "facts": ["Weighs 90 kg"], "sensitive": true}}),
        &other,
        Vec::new(),
        Sensitivity::Normal,
    );
    let notes: Vec<_> = set
        .ops
        .iter()
        .filter_map(|op| match op {
            ChangeOp::Create { draft, .. } if draft.kind == ItemKind::Note => Some(draft),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].sensitivity, Sensitivity::Sensitive);
}

/// A verdict with the flag raises the stored item; a flagged new item that merges into a
/// stored one raises it too.
#[test]
fn verdicts_and_merged_duplicates_raise_the_stored_item() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let adds = file(
        json!({"verdicts": [{"item": 1, "verdict": "adds", "details": "140 over 90",
            "price": null, "sensitive": true}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&adds).sensitivity, Some(Sensitivity::Sensitive));
    let unrelated = file(
        json!({"verdicts": [{"item": 1, "verdict": "unrelated", "details": null,
            "price": null, "sensitive": true}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert!(
        unrelated.ops.is_empty(),
        "an unrelated verdict changes nothing"
    );
    let merged = file(
        note(json!({"details": "140 over 90", "sensitive": true})),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(
        only_patch(&merged).sensitivity,
        Some(Sensitivity::Sensitive)
    );
}

/// An older reply without the key parses, and the prompt describes the field.
#[test]
fn the_key_is_optional_and_the_prompt_describes_it() {
    let text = note(json!({})).to_string();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["intent"] = json!("capture");
    value["question"] = json!(null);
    value["people"] = json!([]);
    value["projects"] = json!([]);
    value["updates"] = json!([]);
    value["preferences"] = json!([]);
    value["word_fixes"] = json!([]);
    assert!(parse_filing(&value.to_string()).is_ok());
    let prompt = crate::quick_pass::prompt_template();
    assert!(prompt.contains("\"sensitive\": true only when"));
    assert!(prompt.contains("SENSITIVE:"));
}

/// An `updates` entry on N plus a flagged new item that duplicates N: the new item is
/// dropped, but the stored item is still raised, in the same update, and listed once.
#[test]
fn a_flagged_duplicate_of_a_touched_item_still_raises_it() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let mut parts = note(json!({"sensitive": true}));
    parts["updates"] = json!([{"item": 1, "details": "High"}]);
    let (set, summary) = file_with_summary(parts, &stored_note, Vec::new(), Sensitivity::Normal);
    assert_eq!(only_patch(&set).sensitivity, Some(Sensitivity::Sensitive));
    assert_eq!(summary.updated, vec!["Blood pressure".to_string()]);
    assert_eq!(summary.raised, vec!["Blood pressure".to_string()]);
}

/// An update on N then a flagged verdict on N: the verdict's change is dropped, its flag
/// is not. A verdict raise shows in the receipt's updated and raised lists.
#[test]
fn a_flagged_verdict_on_a_touched_item_still_raises_it() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let (set, summary) = file_with_summary(
        json!({
            "updates": [{"item": 1, "details": "High"}],
            "verdicts": [{"item": 1, "verdict": "adds", "details": "140", "price": null,
                "sensitive": true}]
        }),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&set).sensitivity, Some(Sensitivity::Sensitive));
    assert_eq!(summary.updated, vec!["Blood pressure".to_string()]);
    assert_eq!(summary.raised, vec!["Blood pressure".to_string()]);
    // A plain verdict raise (nothing touched before) is listed too, for the lock.
    let (_, plain) = file_with_summary(
        json!({"verdicts": [{"item": 1, "verdict": "adds", "details": "140", "price": null,
            "sensitive": true}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(plain.updated, vec!["Blood pressure".to_string()]);
    assert_eq!(plain.raised, vec!["Blood pressure".to_string()]);
}

/// A Thing this filing already created, reused by a flagged `acquired` verdict, is raised.
#[test]
fn a_flagged_acquired_verdict_raises_the_reused_thing() {
    let wish = stored(ItemKind::Intention, "Insulin pump", "");
    let mut parts = json!({"verdicts": [{"item": 1, "verdict": "acquired", "details": null,
        "price": null, "title": "Insulin pump", "sensitive": true}]});
    parts["items"] = note(json!({"kind": "thing", "title": "Insulin pump"}))["items"].clone();
    let set = file(parts, &wish, Vec::new(), Sensitivity::Normal);
    let things: Vec<_> = set
        .ops
        .iter()
        .filter_map(|op| match op {
            ChangeOp::Create { draft, .. } if draft.kind == ItemKind::Thing => Some(draft),
            _ => None,
        })
        .collect();
    assert_eq!(things.len(), 1, "one Thing, reused");
    assert_eq!(things[0].sensitivity, Sensitivity::Sensitive);
}

/// [`file`], with the capture's text replaced by `text` — for a verdict whose link must
/// have been shown in the message (R12).
fn file_text(value: serde_json::Value, item: &Item, text: &str, level: Sensitivity) -> ChangeSet {
    let shown = vec![crate::context::NumberedItem {
        id: item.id,
        kind: item.kind,
        title: item.title.clone(),
        line: format!("[1] {} \"{}\"", item.kind, item.title),
    }];
    let mut message = capture(text);
    message.input.sensitivity = level;
    to_change_set_with(
        &reply(body(value)),
        &ctx(shown),
        &message,
        &Known::new(Vec::new()),
        None,
        std::slice::from_ref(item),
        &std::collections::BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap()
    .0
}

/// A `repeats` verdict on a `Sensitive` capture raises only when the model flagged it or
/// the update really changes the item: a dormant self-patch with no new link changes
/// nothing, so nothing is raised — also as a second verdict on an item this filing has
/// already touched, where the dropped repeat raises nothing either.
#[test]
fn a_sensitive_repeat_changing_nothing_does_not_raise() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let alone = file(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Sensitive,
    );
    assert_eq!(
        only_patch(&alone).sensitivity,
        None,
        "a repeat that changes nothing is not raised"
    );
    // A `changes` verdict carrying nothing touches the item without raising it, and a
    // `repeats` second on it leaves no op at all.
    let second = file(
        json!({
            "verdicts": [
                {"item": 1, "verdict": "changes", "details": null, "price": null},
                {"item": 1, "verdict": "repeats", "details": null, "price": null}
            ]
        }),
        &stored_note,
        Vec::new(),
        Sensitivity::Sensitive,
    );
    assert!(
        second.ops.is_empty(),
        "a repeat on a touched item raises nothing: {:?}",
        second.ops
    );
}

/// A flagged `repeats` verdict raises the item whatever it carries: the flag is the
/// model's word that the message is sensitive about it.
#[test]
fn a_flagged_repeat_still_raises() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let (set, summary) = file_with_summary(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null,
            "sensitive": true}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Normal,
    );
    assert_eq!(only_patch(&set).sensitivity, Some(Sensitivity::Sensitive));
    assert_eq!(summary.raised, vec!["Blood pressure".to_string()]);
}

/// A `repeats` verdict on a `Sensitive` capture that brings a link the item does not
/// carry changes the item: it is raised, and the link stands.
#[test]
fn a_repeat_bringing_a_new_link_raises_on_a_sensitive_capture() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let set = file_text(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null,
            "url": "https://new.example/x"}]}),
        &stored_note,
        "the reading is at https://new.example/x",
        Sensitivity::Sensitive,
    );
    let patch = only_patch(&set);
    assert_eq!(
        patch.sensitivity,
        Some(Sensitivity::Sensitive),
        "the new link makes the repeat a change, so the capture raises it"
    );
    assert_eq!(
        patch.url,
        Some(Some("https://new.example/x".to_string())),
        "the link the verdict carries stands"
    );
}

/// A repeat on a stored item with a URL: only a link the verdict **sets**, different
/// from the stored one, changes the item — no link in the verdict and the same link
/// raise nothing (an absent patch url is no change).
#[test]
fn a_repeat_on_an_item_with_a_url_raises_only_for_a_new_link() {
    let mut stored_note = stored(ItemKind::Note, "Blood pressure", "");
    stored_note.url = Some("https://old.example/x".to_string());
    // No link in the verdict: the self-patch carries none — nothing changes.
    let alone = file(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Sensitive,
    );
    assert_eq!(
        only_patch(&alone).sensitivity,
        None,
        "a repeat without a link raises nothing, url and all"
    );
    // The same link: it stands as it is — nothing changes.
    let same = file_text(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null,
            "url": "https://old.example/x"}]}),
        &stored_note,
        "the reading is at https://old.example/x",
        Sensitivity::Sensitive,
    );
    assert_eq!(
        only_patch(&same).sensitivity,
        None,
        "the same link is no change"
    );
    // A different link: the item changes, so the capture raises it.
    let different = file_text(
        json!({"verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null,
            "url": "https://new.example/x"}]}),
        &stored_note,
        "the reading is at https://new.example/x",
        Sensitivity::Sensitive,
    );
    assert_eq!(
        only_patch(&different).sensitivity,
        Some(Sensitivity::Sensitive),
        "a new link is a change, so the capture raises it"
    );
}

/// A Sensitive capture that updates a Normal stored item raises it to the capture's
/// level, with no lock (nothing was raised above the capture); an item it only mentions
/// stays as it was.
#[test]
fn a_sensitive_capture_raises_the_items_it_updates() {
    let stored_note = stored(ItemKind::Note, "Blood pressure", "");
    let (set, summary) = file_with_summary(
        json!({"updates": [{"item": 1, "details": "High"}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Sensitive,
    );
    assert_eq!(only_patch(&set).sensitivity, Some(Sensitivity::Sensitive));
    assert!(summary.raised.is_empty());
    let (set, _) = file_with_summary(
        json!({"verdicts": [{"item": 1, "verdict": "unrelated", "details": null, "price": null}]}),
        &stored_note,
        Vec::new(),
        Sensitivity::Sensitive,
    );
    assert!(set.ops.is_empty());
}
