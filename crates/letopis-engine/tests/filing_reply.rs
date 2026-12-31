//! The filing reply builder in `letopis-testkit::filing` against the parser the
//! engine really runs: the canonical keys parse, a missing optional key parses
//! the same as an empty one, and `verdicts: []` is a different value from none.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use letopis_engine::filing::{
    Due, FilingError, Intent, NewItemKind, UpdateStatus, Verdict, parse_filing,
};
use letopis_testkit::filing::{FilingItem, FilingReply};
use serde_json::json;

/// Missing and empty optional keys parse the same: `question` null or absent,
/// `met` empty or absent. `verdicts: []` is NOT the same as absent — absent
/// parses as `None` (the quick pass repairs), `[]` parses as `Some([])`.
#[test]
fn missing_and_empty_keys_parse_the_same() {
    let base = FilingReply::new("capture").build();
    let parsed = parse_filing(&base.to_string()).expect("the builder's reply parses");
    assert_eq!(parsed.verdicts, None, "absent verdicts parse as None");

    // The builder writes `question: null`; the key absent parses the same.
    let mut without_question = base.clone();
    without_question
        .as_object_mut()
        .expect("the reply is an object")
        .remove("question");
    assert_eq!(
        parse_filing(&without_question.to_string()).expect("parses without question"),
        parsed,
        "question null and question absent parse the same"
    );

    // The builder leaves `met` out; `met: []` parses the same.
    let mut with_met = base.clone();
    with_met["met"] = json!([]);
    assert_eq!(
        parse_filing(&with_met.to_string()).expect("parses with empty met"),
        parsed,
        "met absent and met [] parse the same"
    );

    // `verdicts: []` differs from absent: None vs Some(vec![]).
    let mut with_verdicts = base.clone();
    with_verdicts["verdicts"] = json!([]);
    let parsed_verdicts =
        parse_filing(&with_verdicts.to_string()).expect("parses with empty verdicts");
    assert_ne!(
        parsed.verdicts, parsed_verdicts.verdicts,
        "verdicts [] is not the same value as absent"
    );
    assert_eq!(parsed_verdicts.verdicts, Some(Vec::new()));
}

/// Every setter's value parses, and the parsed reply carries what was set: the
/// question, the item with every item setter, people, updates, verdicts, met and
/// the user.
#[test]
fn the_builder_output_parses_with_every_setter_used() {
    let built = FilingReply::new("both")
        .question("should I order one?")
        .item(
            FilingItem::new("task", "Order a pump")
                .details(Some("for the G3 rack"))
                .person("Ivan")
                .project("Home lab")
                .due("2026-12-11")
                .url("https://example.com/pump"),
        )
        .people(json!([{"name": "Ivan", "facts": ["rides a bike"]}]))
        .updates(json!([{
            "item": 1, "status": "done", "title": null, "details": null,
            "price": null, "due": null
        }]))
        .verdicts(json!([{"item": 1, "verdict": "changes", "details": null, "price": null}]))
        .met(json!([1]))
        .owner(json!({"name": "Georgi", "facts": ["likes black coffee"]}))
        .build();

    let parsed = parse_filing(&built.to_string()).expect("every setter's value parses");
    assert_eq!(parsed.intent, Intent::Both);
    assert_eq!(parsed.question.as_deref(), Some("should I order one?"));
    assert_eq!(parsed.items.len(), 1);
    let item = &parsed.items[0];
    assert_eq!(item.kind, NewItemKind::Task);
    assert_eq!(item.title, "Order a pump");
    assert_eq!(item.details.as_deref(), Some("for the G3 rack"));
    assert_eq!(item.person.as_deref(), Some("Ivan"));
    assert_eq!(item.project.as_deref(), Some("Home lab"));
    assert_eq!(
        item.due,
        Some(Due::Date("2026-12-11".parse().expect("the date parses"))),
        "the due anchor parses to the date it was set to"
    );
    assert_eq!(item.url.as_deref(), Some("https://example.com/pump"));
    assert_eq!(parsed.people.len(), 1);
    assert_eq!(parsed.people[0].name, "Ivan");
    assert_eq!(parsed.people[0].facts, vec!["rides a bike"]);
    assert_eq!(parsed.updates.len(), 1);
    assert_eq!(parsed.updates[0].item, 1);
    assert_eq!(parsed.updates[0].status, Some(UpdateStatus::Done));
    assert_eq!(parsed.verdicts.as_ref().map(Vec::len), Some(1));
    let verdict = &parsed.verdicts.expect("verdicts were set")[0];
    assert_eq!(verdict.item, 1);
    assert_eq!(verdict.verdict, Verdict::Changes);
    assert_eq!(parsed.met, vec![1]);
    assert_eq!(
        parsed.self_.as_ref().and_then(|s| s.name.as_deref()),
        Some("Georgi")
    );
    assert_eq!(
        parsed.self_.expect("self was set").facts,
        vec!["likes black coffee"]
    );
}

/// A reply without a required list is refused: `items` is not optional, so a
/// builder that stopped writing it breaks every recorded reply.
#[test]
fn a_reply_without_a_required_list_is_refused() {
    let mut built = FilingReply::new("capture").build();
    built
        .as_object_mut()
        .expect("the reply is an object")
        .remove("items");
    let err = parse_filing(&built.to_string()).expect_err("items is required");
    match err {
        FilingError::Invalid(message) => {
            assert!(
                message.contains("items"),
                "the refusal names `items`: {message}"
            );
        }
        other => panic!("expected FilingError::Invalid, got {other:?}"),
    }
}
