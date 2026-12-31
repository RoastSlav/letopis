//! Filing dates: the model writes the meaning of a date as a structured
//! shape — never a copied phrase — and the code does the calendar math against the
//! capture's own time in the user's zone. Every shape and its edges, the invalid
//! shapes that ask for a repair, and the Bulgarian message through a fake model
//! reply.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::Timestamp;
use jiff::civil::Date;
use letopis_core::capture::{Capture, CaptureStatus, Enrichment};
use letopis_core::ids::CaptureId;
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::{ItemQuery, ItemRead};
use letopis_engine::context::FilingContext;
use letopis_engine::filing::{Known, parse_filing, to_change_set_with};
use letopis_engine::quick_pass::QuickPass;
use letopis_testkit::fixtures::{date, sofia, text_capture, ts};
use serde_json::json;

/// The capture's moment: 2026-12-08 10:00 UTC, a Tuesday, 12:00 in Sofia.
fn said_at() -> Timestamp {
    ts("2026-12-08T10:00:00Z")
}

/// A capture said at `said` — the edges that need another day use it; the default
/// moment is 2026-12-08 10:00 UTC, a Tuesday, 12:00 in Sofia.
fn capture_at(said: &str) -> Capture {
    Capture {
        id: CaptureId::new(),
        input: text_capture("the message", ts(said)),
        enrichment: Enrichment::default(),
        status: CaptureStatus::Enriched,
        error: None,
        saved_at: said_at(),
        processed_at: None,
    }
}

fn ctx() -> FilingContext {
    FilingContext {
        now_local: "Tuesday 2026-12-08 12:00 (Europe/Sofia)".to_string(),
        arrival: "typed on Discord".to_string(),
        message: "the message".to_string(),
        recent: Vec::new(),
        items: Vec::new(),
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
        sensitivity: letopis_core::item::Sensitivity::Normal,
    }
}

/// Files one new task whose "due" is `due` (a shape) and returns the stored draft's
/// date, from the capture's own time 2026-12-08 10:00 UTC (Tuesday, 12:00 Sofia).
fn due_of(due: serde_json::Value) -> Option<Date> {
    due_of_at(due, "2026-12-08T10:00:00Z")
}

/// As [`due_of`], with the capture said at `said`.
fn due_of_at(due: serde_json::Value, said: &str) -> Option<Date> {
    let json = parse_filing(
        &json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call the dentist", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": due, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        })
        .to_string(),
    )
    .unwrap();
    let (set, _) = to_change_set_with(
        &json,
        &ctx(),
        &capture_at(said),
        &Known::default(),
        None,
        &[],
        &std::collections::BTreeMap::new(),
        &sofia(),
    )
    .unwrap();
    match &set.ops[0] {
        letopis_core::change::ChangeOp::Create { draft, .. } => draft.due,
        other => panic!("expected a create, got {other:?}"),
    }
}

/// 1. An exact date stays as it is; `{"in": {...}}` is the capture's time plus an
///    offset: tomorrow, in 3 days (Friday), in 2 weeks, in a year.
#[test]
fn exact_dates_and_in_offsets() {
    assert_eq!(due_of(json!("2026-12-12")), Some(date("2026-12-12")));
    assert_eq!(due_of(json!({"in": {"days": 1}})), Some(date("2026-12-09")));
    assert_eq!(due_of(json!({"in": {"days": 3}})), Some(date("2026-12-11")));
    assert_eq!(
        due_of(json!({"in": {"weeks": 2}})),
        Some(date("2026-12-22"))
    );
    assert_eq!(
        due_of(json!({"in": {"years": 1}})),
        Some(date("2027-12-08"))
    );
}

/// 2. A negative offset is a past event: `{"in": {"days": -3}}` from Tuesday
///    2026-12-08 is 2026-12-05.
#[test]
fn negative_offsets_are_past_events() {
    assert_eq!(
        due_of(json!({"in": {"days": -3}})),
        Some(date("2026-12-05"))
    );
}

/// 3. Months clamp to the month's end: `{"in": {"months": 1}}` from 2027-01-31 is
///    2027-02-28 — February has no 31st.
#[test]
fn month_offsets_clamp_to_the_month_end() {
    assert_eq!(
        due_of_at(json!({"in": {"months": 1}}), "2027-01-31T10:00:00Z"),
        Some(date("2027-02-28"))
    );
}

/// 4. `{"end_of": ...}` dates the whole period: the week's Sunday,
///    the month's last day, December 31 — this period (offset 0) or later ones.
///    Said on the Sunday itself, the week's end is that same day.
#[test]
fn end_of_shapes_date_the_whole_period() {
    assert_eq!(due_of(json!({"end_of": "week"})), Some(date("2026-12-13")));
    assert_eq!(
        due_of(json!({"end_of": "week", "offset": 1})),
        Some(date("2026-12-20"))
    );
    assert_eq!(due_of(json!({"end_of": "month"})), Some(date("2026-12-31")));
    assert_eq!(
        due_of(json!({"end_of": "month", "offset": 1})),
        Some(date("2027-01-31"))
    );
    assert_eq!(due_of(json!({"end_of": "year"})), Some(date("2026-12-31")));
    assert_eq!(
        due_of(json!({"end_of": "year", "offset": 1})),
        Some(date("2027-12-31"))
    );
    assert_eq!(
        due_of_at(json!({"end_of": "week"}), "2026-12-13T10:00:00Z"),
        Some(date("2026-12-13")),
        "said on the Sunday, the week ends that day"
    );
}

/// 5. `{"weekday": 5}` from Tuesday 2026-12-08 is Friday 2026-12-11 — and never
///    today: said on a Friday, it is the Friday a week later; the offset adds weeks.
#[test]
fn weekday_shapes_never_land_on_today() {
    assert_eq!(due_of(json!({"weekday": 5})), Some(date("2026-12-11")));
    assert_eq!(
        due_of_at(json!({"weekday": 5}), "2026-12-11T10:00:00Z"),
        Some(date("2026-12-18")),
        "said on a Friday, the next one is a week later"
    );
    assert_eq!(
        due_of(json!({"weekday": 5, "offset": 1})),
        Some(date("2026-12-18"))
    );
}

/// 6. `{"month": ...}` is the next occurrence on or after the capture's day: March
///    has passed, so `{"month": 3}` is 2027-03-31 (the month's last day); with a day
///    it is that day; December 12 is still ahead, so `{"month": 12, "day": 12}` stays
///    this year; a day the month does not have falls to its last day.
#[test]
fn month_shapes_take_the_next_occurrence() {
    assert_eq!(due_of(json!({"month": 3})), Some(date("2027-03-31")));
    assert_eq!(
        due_of(json!({"month": 3, "day": 12})),
        Some(date("2027-03-12"))
    );
    assert_eq!(
        due_of(json!({"month": 12, "day": 12})),
        Some(date("2026-12-12"))
    );
    assert_eq!(
        due_of_at(json!({"month": 2, "day": 30}), "2027-01-15T10:00:00Z"),
        Some(date("2027-02-28")),
        "February 30 falls to the month's last day"
    );
}

/// 7. A phrase string, an unknown key, an out-of-range number: all invalid at the
///    parse boundary (R13 — the repair path names them), never guessed.
#[test]
fn invalid_due_shapes_are_refused_not_guessed() {
    for bad in [
        json!("next friday"),
        json!("after a year or two"),
        json!({"in": {"hours": 3}}),
        json!({"in": {"days": 3, "weeks": 3}}),
        json!({"in": {"days": 4000}}),
        json!({"weekday": 8}),
        json!({"weekday": 0}),
        json!({"weekday": 5, "offset": -1}),
        json!({"end_of": "week", "offset": -1}),
        json!({"month": 13}),
        json!({"month": 3, "day": 32}),
        json!({"end_of": "decade"}),
        json!({"when": "soon"}),
    ] {
        let value = json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call the dentist", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": bad, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        });
        assert!(
            parse_filing(&value.to_string()).is_err(),
            "{bad} should be refused"
        );
    }
}

/// 8. The whole pass resolves a due shape end to end: the model writes
///    `{"in": {"days": 3}}` and the stored item carries the resolved date (the
///    wiring: the quick pass passes the user's zone and the capture's own time).
#[tokio::test]
async fn the_pass_resolves_a_due_shape_end_to_end() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call the dentist", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": {"in": {"days": 3}}, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("the dentist says come back in 3 days")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let task = items
        .iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task was filed");
    assert_eq!(
        task.due,
        Some(date("2026-12-11")),
        "the due shape was resolved in code"
    );
}

/// 9. The kitchen case end to end: "after a year or two" is the model's own reading —
///    waiting_on "time" with the check date a year out (`{"in": {"years": 1}}`) — so
///    the vague future comes back for a check instead of being dropped.
#[tokio::test]
async fn a_year_or_two_files_a_check_date_a_year_out() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Kitchen rig", "details": null,
                "person": null, "project": null, "strength": "someday",
                "waiting_on": "time", "due": {"in": {"years": 1}},
                "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture(
            "I have given up on the balcony for now, it will come maybe after a year or two",
        )
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let kitchen = items
        .iter()
        .find(|item| item.title == "Kitchen rig")
        .expect("the intention was filed");
    assert_eq!(
        kitchen.due,
        Some(date("2027-12-08")),
        "the check date is a year out from the message's own time"
    );
    assert_eq!(
        kitchen.waiting_on.as_deref(),
        Some("time"),
        "the model's own field says it waits on time"
    );
}

/// 10. A copied phrase is never guessed: the first reply carries "after a year or
///     two" as a string — refused at the parse boundary — and the repair reply's
///     shape files (R13). waiting_on "time" stands only because the model says it.
#[tokio::test]
async fn a_phrase_due_is_repaired_not_guessed() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Kitchen rig", "details": null,
                "person": null, "project": null, "strength": "someday",
                "waiting_on": null, "due": "after a year or two",
                "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Kitchen rig", "details": null,
                "person": null, "project": null, "strength": "someday",
                "waiting_on": "time", "due": {"in": {"years": 1}},
                "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture(
            "I have given up on the balcony for now, it will come maybe after a year or two",
        )
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert_eq!(
        tb.models.requests_for(Role::QuickPass).len(),
        2,
        "the phrase was refused once, then repaired"
    );
    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let kitchen = items
        .iter()
        .find(|item| item.title == "Kitchen rig")
        .expect("the intention was filed");
    assert_eq!(
        kitchen.due,
        Some(date("2027-12-08")),
        "the repaired shape files the check date"
    );
    assert_eq!(
        kitchen.waiting_on.as_deref(),
        Some("time"),
        "the repaired reply's own field says it waits on time"
    );
}

/// 11. A Bulgarian message through a fake model reply: "следващия петък" files as
///     `{"weekday": 5}` — the model reads the meaning, the code does the math.
#[tokio::test]
async fn a_bulgarian_message_files_the_weekday_shape() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call Ivan", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": {"weekday": 5}, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "verdicts": [], "met": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("следващия петък трябва да обадя на Иван")
        .await;

    QuickPass::new(tb.deps()).file(id).await.unwrap();

    let items = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    let task = items
        .iter()
        .find(|item| item.kind == ItemKind::Task)
        .expect("the task was filed");
    assert_eq!(
        task.due,
        Some(date("2026-12-11")),
        "следващия петък is the Friday shape"
    );
}
