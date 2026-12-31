//! Unit tests for the filing translation: pure data, no ports,
//! plus person facts and the parsing of the reply.

use super::*;
use crate::context::NumberedItem;
use letopis_core::capture::{CaptureKind, CaptureSource, CaptureStatus, Enrichment, NewCapture};
use letopis_core::change::{ChangeOp, ItemDraft, ItemRef};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{ItemStatus, Origin, Provenance, Sensitivity, Topic};
use serde_json::json;

fn now() -> jiff::Timestamp {
    "2026-12-09T08:00:00Z".parse().unwrap()
}

/// A capture as the quick pass holds it: `text` said on Discord just now. Shared
/// with [`super::repeat_tests`] (R7: the two test files stay under the line limit).
pub(super) fn capture(text: &str) -> Capture {
    Capture {
        id: CaptureId::new(),
        input: NewCapture {
            source: CaptureSource::Discord,
            kind: CaptureKind::Text,
            raw_text: text.to_string(),
            files: Vec::new(),
            said_at: now(),
            channel: Some("dm".into()),
            imported_from: None,
            sensitivity: Sensitivity::Normal,
        },
        enrichment: Enrichment::default(),
        status: CaptureStatus::Enriched,
        error: None,
        saved_at: now(),
        processed_at: None,
    }
}

/// The filing context as the model sees it: the shown items, nothing else known.
/// Shared with [`super::repeat_tests`].
pub(super) fn ctx(items: Vec<NumberedItem>) -> FilingContext {
    FilingContext {
        now_local: "Wednesday 2026-12-09 10:00 (Europe/Sofia)".into(),
        arrival: "typed on Discord".into(),
        message: String::new(),
        recent: Vec::new(),
        items,
        waiting: Vec::new(),
        people: Vec::new(),
        projects: Vec::new(),
        topics: Vec::new(),
        vocabulary: Vec::new(),
        preferences: Vec::new(),
        waiting_values: Vec::new(),
        me_excerpt: Vec::new(),
        last_bayun_question: None,
        mention_lines: Vec::new(),
        sensitivity: Sensitivity::Normal,
    }
}

/// The reply as `parse_filing` would hold it. Shared with [`super::repeat_tests`].
pub(super) fn reply(value: serde_json::Value) -> FilingJson {
    parse_filing(&value.to_string()).unwrap()
}

/// A stored item as the context's numbered list would carry it. Shared with
/// [`super::repeat_tests`].
pub(super) fn stored(kind: ItemKind, title: &str, body: &str) -> Item {
    Item {
        id: ItemId::new(),
        kind,
        title: title.into(),
        body: body.into(),
        url: None,
        price: None,
        status: kind.default_status(),
        strength: None,
        due: None,
        due_time: None,
        acquired: None,
        warranty_until: None,
        repeat: None,
        waiting_on: None,
        aliases: Vec::new(),
        project: None,
        person: None,
        topics: Vec::new(),
        provenance: Provenance::Extracted,
        origin: Origin::Said,
        dormant: false,
        dormant_since: None,
        sensitivity: Sensitivity::Normal,
        captures: Vec::new(),
        created_at: now(),
        updated_at: now(),
    }
}

/// The draft of the change set's op at `index`, which must be a create. Shared with
/// [`super::repeat_tests`].
pub(super) fn draft_at(set: &ChangeSet, index: usize) -> &ItemDraft {
    match &set.ops[index] {
        ChangeOp::Create { draft, .. } => draft,
        other => panic!("op {index} is not a create: {other:?}"),
    }
}

/// A new task and a new person: the person is created first and the task
/// refers to it with `ItemRef::New(0)`; the summary lists both.
#[test]
fn new_task_and_new_person() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Call Ivan about the bike", "details": null,
            "person": "Ivan", "project": null, "strength": null, "waiting_on": null,
            "due": "2026-12-11", "url": null, "price": null, "topics": ["bike"]
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("remind me to call Ivan about the bike on Friday"),
        &Known::default(),
    )
    .unwrap();
    assert_eq!(set.ops.len(), 2);
    assert_eq!(draft_at(&set, 0).kind, ItemKind::Person);
    assert_eq!(draft_at(&set, 0).title, "Ivan");
    let task = draft_at(&set, 1);
    assert_eq!(task.kind, ItemKind::Task);
    assert_eq!(task.person, Some(ItemRef::New(0)));
    assert_eq!(task.due, Some("2026-12-11".parse().unwrap()));
    assert_eq!(task.topics, vec![Topic::parse("bike").unwrap()]);
    assert_eq!(task.provenance, Provenance::Extracted);
    assert_eq!(task.origin, Origin::Said);
    assert_eq!(set.run, RunKind::Filing);
    assert!(set.validate().is_ok());
    assert_eq!(
        summary.created,
        vec![
            (ItemKind::Person, "Ivan".to_string()),
            (ItemKind::Task, "Call Ivan about the bike".to_string()),
        ]
    );
    assert_eq!(summary.people, vec!["Ivan".to_string()]);
}

/// A known project is used as it is, with no duplicate; a summary replaces
/// the body of a known project.
#[test]
fn known_project_is_not_duplicated() {
    let car = stored(ItemKind::Project, "The car", "");
    let known = Known::new(vec![car.clone()]);
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Fix the brake light", "details": null,
            "person": null, "project": "the car", "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": ["car"]
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) =
        to_change_set(&json, &ctx(Vec::new()), &capture("brake light"), &known).unwrap();
    assert_eq!(set.ops.len(), 1);
    assert_eq!(draft_at(&set, 0).project, Some(ItemRef::Existing(car.id)));
    assert!(
        summary
            .created
            .iter()
            .all(|(kind, ..)| *kind == ItemKind::Task)
    );

    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [], "projects": [{"name": "The car", "summary": "A diesel estate."}],
        "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) =
        to_change_set(&json, &ctx(Vec::new()), &capture("the car changed"), &known).unwrap();
    assert_eq!(set.ops.len(), 1);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, car.id);
            assert_eq!(patch.body.as_deref(), Some("A diesel estate."));
        }
        other => panic!("expected an update, got {other:?}"),
    }
}

/// A person and a project with the same name stay apart: the task's `person` is
/// the Person it created, its `project` the Project.
#[test]
fn same_name_person_and_project_stay_apart() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Ask Mila", "details": null,
            "person": "Mila", "project": "Mila", "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [{ "name": "Mila", "facts": [] }],
        "projects": [{ "name": "Mila", "summary": null }],
        "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("ask mila about the bike"),
        &Known::default(),
    )
    .unwrap();
    assert_eq!(set.ops.len(), 3);
    match &set.ops[0] {
        ChangeOp::Create { draft, .. } => assert_eq!(draft.kind, ItemKind::Person),
        other => panic!("expected a person create, got {other:?}"),
    }
    match &set.ops[1] {
        ChangeOp::Create { draft, .. } => assert_eq!(draft.kind, ItemKind::Project),
        other => panic!("expected a project create, got {other:?}"),
    }
    let task = draft_at(&set, 2);
    assert_eq!(task.kind, ItemKind::Task);
    assert_eq!(task.person, Some(ItemRef::New(0)), "the person comes first");
    assert_eq!(
        task.project,
        Some(ItemRef::New(1)),
        "the project, not the person"
    );
    assert_eq!(
        summary.created,
        vec![
            (ItemKind::Person, "Mila".to_string()),
            (ItemKind::Project, "Mila".to_string()),
            (ItemKind::Task, "Ask Mila".to_string()),
        ]
    );
}

/// A URL the model was not shown is dropped (R12) — the item stays, with a
/// warning; a URL that was in the message is kept.
#[test]
fn unshown_urls_are_dropped() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [
            {
                "kind": "note", "title": "A page", "details": null, "person": null,
                "project": null, "strength": null, "waiting_on": null, "due": null,
                "url": "https://ok.example/page", "price": null, "topics": []
            },
            {
                "kind": "note", "title": "Another page", "details": null, "person": null,
                "project": null, "strength": null, "waiting_on": null, "due": null,
                "url": "https://bad.example/nope", "price": null, "topics": []
            }
        ],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("see https://ok.example/page"),
        &Known::default(),
    )
    .unwrap();
    assert_eq!(
        draft_at(&set, 0).url.as_deref(),
        Some("https://ok.example/page"),
        "a shown URL is kept"
    );
    assert_eq!(draft_at(&set, 1).url, None, "an unshown URL is dropped");
    assert_eq!(summary.warnings.len(), 1);
    assert!(
        summary.warnings[0].contains("https://bad.example/nope"),
        "the warning names the URL"
    );
}

/// A 500-char title is stored cut to the cap (the engine's cap is core's
/// `MAX_TITLE_CHARS`, the longest title that can be stored), and details are cut to
/// their cap, char-safe.
#[test]
fn long_titles_and_details_are_cut() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "x".repeat(500), "details": "y".repeat(5000),
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": null, "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("a long message"),
        &Known::default(),
    )
    .unwrap();
    let draft = draft_at(&set, 0);
    assert_eq!(
        draft.title.chars().count(),
        MAX_TITLE_CHARS,
        "a 500-char title is cut to the cap"
    );
    assert_eq!(
        draft.body.chars().count(),
        2000,
        "details are cut to their cap"
    );
}

/// An update by number maps the status per kind: a task becomes `Done`, an
/// intention `Achieved`; a number that is not in the list is an error.
#[test]
fn updates_by_number_map_per_kind() {
    let task_id = ItemId::new();
    let intention_id = ItemId::new();
    let ctx = ctx(vec![
        NumberedItem {
            id: task_id,
            kind: ItemKind::Task,
            title: "Call the dentist".to_string(),
            line: "[1] task \"Call the dentist\"".to_string(),
        },
        NumberedItem {
            id: intention_id,
            kind: ItemKind::Intention,
            title: "Learn jiff".to_string(),
            line: "[2] intention \"Learn jiff\"".to_string(),
        },
    ]);
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [
            {"item": 1, "status": "done", "title": null, "details": null, "price": null, "due": null},
            {"item": 2, "status": "done", "title": null, "details": null, "price": null, "due": null}
        ],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) =
        to_change_set(&json, &ctx, &capture("all done"), &Known::default()).unwrap();
    assert_eq!(set.ops.len(), 2);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, task_id);
            assert_eq!(patch.status, Some(ItemStatus::Done));
        }
        other => panic!("expected an update, got {other:?}"),
    }
    match &set.ops[1] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, intention_id);
            assert_eq!(patch.status, Some(ItemStatus::Achieved));
        }
        other => panic!("expected an update, got {other:?}"),
    }
    assert_eq!(
        summary.closed,
        vec![
            "Call the dentist → done".to_string(),
            "Learn jiff → achieved".to_string()
        ]
    );

    let json = reply(json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [{"item": 9, "status": "done", "title": null, "details": null, "price": null, "due": null}],
        "preferences": [], "word_fixes": []
    }));
    let err = to_change_set(&json, &ctx, &capture("x"), &Known::default()).unwrap_err();
    assert!(matches!(err, FilingError::UnknownNumber(9)), "got {err:?}");
}

/// Invalid topics are dropped, more than three are cut, and a due no shape
/// covers (a copied phrase) is refused at the parse boundary — the repair
/// path (R13) — never dropped silently.
#[test]
fn bad_topics_are_dropped_and_phrase_due_shapes_are_refused() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Book the trip", "details": null, "person": null,
            "project": null, "strength": null, "waiting_on": null, "due": null,
            "url": null, "price": null,
            "topics": ["trips", "--", "car", "gifts", "home-lab", "!!"]
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set(
        &json,
        &ctx(Vec::new()),
        &capture("book the trip"),
        &Known::default(),
    )
    .unwrap();
    let draft = draft_at(&set, 0);
    assert_eq!(
        draft.topics,
        vec![
            Topic::parse("trips").unwrap(),
            Topic::parse("car").unwrap(),
            Topic::parse("gifts").unwrap(),
        ],
        "invalid topics dropped, at most three"
    );
    // A phrase in "due" is not a shape: the reply is refused, so the pass repairs (R13).
    let phrase = json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "task", "title": "Book the trip", "details": null, "person": null,
            "project": null, "strength": null, "waiting_on": null, "due": "31-12-2026",
            "url": null, "price": null, "topics": []
        }],
        "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
    });
    let err = parse_filing(&phrase.to_string()).unwrap_err();
    assert!(
        matches!(err, FilingError::Invalid(_)),
        "a phrase due: {err:?}"
    );
}

/// Facts about a known person become lines added to the body; facts already there
/// are not repeated.
#[test]
fn person_facts_append_to_the_body() {
    let ivan = stored(ItemKind::Person, "Ivan", "Likes bikes.");
    let known = Known::new(vec![ivan.clone()]);
    let json = reply(json!({
        "intent": "capture", "question": null, "items": [],
        "people": [{"name": "ivan", "facts": ["Likes bikes.", "Size 42"]}],
        "projects": [], "updates": [], "preferences": [], "word_fixes": []
    }));
    let (set, _) = to_change_set(&json, &ctx(Vec::new()), &capture("ivan"), &known).unwrap();
    assert_eq!(set.ops.len(), 1);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, ivan.id);
            assert_eq!(patch.body.as_deref(), Some("Likes bikes.\nSize 42"));
        }
        other => panic!("expected an update, got {other:?}"),
    }
}

/// The reply is parsed tolerating fences and a sentence, and refused when it is not
/// the filing shape (rule R13).
#[test]
fn parse_filing_tolerates_fences_and_refuses_garbage() {
    let value = json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [], "preferences": [], "word_fixes": []
    });
    assert!(parse_filing(&value.to_string()).is_ok());
    assert!(parse_filing(&format!("```json\n{value}\n```")).is_ok());
    assert!(parse_filing(&format!("Sure! {value} There you go.")).is_ok());
    assert!(parse_filing("not json at all").is_err());
    let extra = json!({
        "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
        "updates": [], "preferences": [], "word_fixes": [], "triggers": ["money_in"]
    });
    assert!(
        parse_filing(&extra.to_string()).is_err(),
        "unknown keys are refused"
    );
}
