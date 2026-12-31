//! A failed fetch is recorded as the link's status, never as an item's
//! details. The filing translation drops any proposed body/details carrying one of the
//! capture's recorded fetch errors — the structural signal is the fetch result's own
//! error message, not a list of error phrases.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use letopis_core::capture::{Capture, CaptureStatus, Enrichment};
use letopis_core::error::FetchError;
use letopis_core::ids::CaptureId;
use letopis_core::web_page::LinkPage;
use letopis_engine::context::FilingContext;
use letopis_engine::filing::{Known, parse_filing, to_change_set};
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::fixtures;
use serde_json::Value;

fn now() -> jiff::Timestamp {
    "2026-12-09T08:00:00Z".parse().unwrap()
}

/// A capture whose one link failed to fetch with `error`.
fn capture_with_failed_fetch(url: &str, error: FetchError) -> Capture {
    Capture {
        id: CaptureId::new(),
        input: fixtures::text_capture(&format!("look at {url}"), now()),
        enrichment: Enrichment {
            pages: vec![LinkPage::Failed {
                url: url.to_string(),
                error,
            }],
            ..Enrichment::default()
        },
        status: CaptureStatus::Enriched,
        error: None,
        saved_at: now(),
        processed_at: None,
    }
}

/// A filing reply filing one note titled `title` with `details` and `url`.
fn note_reply(title: &str, details: &str, url: &str) -> Value {
    FilingReply::new("capture")
        .item(
            FilingItem::new("note", title)
                .details(Some(details))
                .url(url),
        )
        .build()
}

/// The single `Create` op's draft body, or a panic.
fn created_body(set: &letopis_core::change::ChangeSet) -> String {
    match &set.ops[..] {
        [letopis_core::change::ChangeOp::Create { draft, .. }] => draft.body.clone(),
        other => panic!("expected one create op, got {other:?}"),
    }
}

/// A details addition that is the fetch error itself is dropped: the note keeps its title
/// and URL (the link's status), the body is empty, and the receipt warns.
#[test]
fn a_details_addition_that_is_a_fetch_error_is_dropped() {
    let error = FetchError::NotFound;
    let json = parse_filing(
        &note_reply(
            "Sensor page",
            &error.to_string(),
            "https://example.com/sensor",
        )
        .to_string(),
    )
    .unwrap();
    let capture = capture_with_failed_fetch("https://example.com/sensor", error);

    let (set, summary) = to_change_set(
        &json,
        &FilingContext::default(),
        &capture,
        &Known::default(),
    )
    .unwrap();

    assert_eq!(
        created_body(&set),
        "",
        "the fetch error was dropped from the details"
    );
    assert!(
        summary.warnings.iter().any(|w| w.contains("fetch error")),
        "the receipt warns about the dropped details: {:?}",
        summary.warnings
    );
}

/// A legitimate description is kept even when the capture has a failed fetch: the guard
/// matches the recorded error, not every body.
#[test]
fn legitimate_details_are_kept_despite_a_failed_fetch() {
    let json = parse_filing(
        &note_reply(
            "Sensor page",
            "A presence sensor for the door",
            "https://example.com/sensor",
        )
        .to_string(),
    )
    .unwrap();
    let capture = capture_with_failed_fetch(
        "https://example.com/sensor",
        FetchError::Blocked { status: 404 },
    );

    let (set, summary) = to_change_set(
        &json,
        &FilingContext::default(),
        &capture,
        &Known::default(),
    )
    .unwrap();

    assert_eq!(
        created_body(&set),
        "A presence sensor for the door",
        "the legitimate details are untouched"
    );
    assert!(
        !summary.warnings.iter().any(|w| w.contains("fetch error")),
        "no warning for legitimate details: {:?}",
        summary.warnings
    );
}
