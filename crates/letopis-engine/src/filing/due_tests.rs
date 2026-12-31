//! Filing date tests: explicit years are kept, never replaced by next-occurrence math.

use super::tests::{capture, ctx, reply};
use super::*;
use jiff::tz::TimeZone;
use letopis_core::change::ChangeOp;
use serde_json::json;
use std::collections::BTreeMap;

/// `parse_due` keeps an explicit year: a month+year shape resolves in that year.
#[test]
fn parse_due_keeps_an_explicit_year() {
    let due = Due::Month {
        month: 1,
        day: None,
        year: Some(2028),
    };
    let said_at: jiff::Timestamp = "2026-12-14T10:00:00Z".parse().unwrap();
    let got = super::parse_due(&due, "renewed till Jan 2028", said_at, &TimeZone::UTC).unwrap();
    assert_eq!(got.to_string(), "2028-01-31");
}

/// A filing with an explicit-year due stores that year (never the next occurrence).
#[test]
fn filing_with_explicit_year_due_stores_that_year() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "event", "title": "Car insurance renewal", "details": "renewed",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": "2028-01-31", "url": null, "price": "310 euro", "topics": []
        }],
        "people": [], "projects": [], "updates": [],
        "verdicts": [],
        "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set_with(
        &json,
        &ctx(Vec::new()),
        &capture("paid the car insurance, 310 euro, renewed till Jan 2028"),
        &Known::default(),
        None,
        &[],
        &BTreeMap::new(),
        &TimeZone::UTC,
    )
    .unwrap();
    let mut saw = false;
    for op in &set.ops {
        if let ChangeOp::Create { draft, .. } = op
            && draft.title == "Car insurance renewal"
        {
            saw = true;
            assert_eq!(
                draft.due.map(|d| d.to_string()),
                Some("2028-01-31".to_string())
            );
            assert_eq!(draft.price.as_deref(), Some("310 euro"));
        }
    }
    assert!(saw, "event should be created: {:?}", set.ops);
}

/// A filing with a structured month+year due (no day) stores that month's last day.
#[test]
fn filing_with_month_and_year_shape_stores_last_day_of_that_year() {
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [{
            "kind": "event", "title": "Car insurance renewal", "details": "renewed",
            "person": null, "project": null, "strength": null, "waiting_on": null,
            "due": {"month": 1, "year": 2028}, "url": null, "price": "310 euro", "topics": []
        }],
        "people": [], "projects": [], "updates": [],
        "verdicts": [],
        "preferences": [], "word_fixes": []
    }));
    let (set, _summary) = to_change_set_with(
        &json,
        &ctx(Vec::new()),
        &capture("paid the car insurance, 310 euro, renewed till Jan 2028"),
        &Known::default(),
        None,
        &[],
        &BTreeMap::new(),
        &TimeZone::UTC,
    )
    .unwrap();
    let mut saw = false;
    for op in &set.ops {
        if let ChangeOp::Create { draft, .. } = op
            && draft.title == "Car insurance renewal"
        {
            saw = true;
            assert_eq!(
                draft.due.map(|d| d.to_string()),
                Some("2028-01-31".to_string())
            );
        }
    }
    assert!(saw, "event should be created: {:?}", set.ops);
}

/// Parsing a month shape with an explicit year through JSON keeps the year.
#[test]
fn parse_month_year_shape_from_json_keeps_year() {
    let due: Due = serde_json::from_value(json!({"month": 1, "year": 2028})).unwrap();
    let said_at: jiff::Timestamp = "2026-12-14T10:00:00Z".parse().unwrap();
    let got = super::parse_due(&due, "renewed till Jan 2028", said_at, &TimeZone::UTC).unwrap();
    assert_eq!(got.to_string(), "2028-01-31");
}

/// An out-of-range year is refused at the parse boundary with a repair message.
#[test]
fn parse_due_refuses_out_of_range_year() {
    let err = serde_json::from_value::<Due>(json!({"month": 1, "year": 10000})).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("out of range"),
        "expected an out-of-range repair message, got: {msg}"
    );
}
