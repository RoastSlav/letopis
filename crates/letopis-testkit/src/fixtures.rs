//! Small helpers for building test data.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{ChangeOp, ItemDraft};
use letopis_core::item::{ItemKind, Sensitivity, Topic};

/// Parses an RFC 3339 timestamp; panics on bad input (tests only).
pub fn ts(s: &str) -> Timestamp {
    s.parse()
        .unwrap_or_else(|e| panic!("bad timestamp {s:?}: {e}"))
}

/// Parses a civil date; panics on bad input (tests only).
pub fn date(s: &str) -> Date {
    s.parse().unwrap_or_else(|e| panic!("bad date {s:?}: {e}"))
}

/// The user's time zone, as the fake clock uses it; panics if the database lacks it
/// (tests only).
pub fn sofia() -> TimeZone {
    TimeZone::get("Europe/Sofia").unwrap_or_else(|e| panic!("Sofia is a time zone: {e}"))
}

/// A topic; panics on bad input (tests only).
pub fn topic(s: &str) -> Topic {
    Topic::parse(s).unwrap_or_else(|e| panic!("bad topic {s:?}: {e}"))
}

/// A typed Discord capture said at `at`.
pub fn text_capture(text: &str, at: Timestamp) -> NewCapture {
    NewCapture {
        source: CaptureSource::Discord,
        kind: CaptureKind::Text,
        raw_text: text.to_string(),
        files: Vec::new(),
        said_at: at,
        channel: Some("dm".into()),
        imported_from: None,
        sensitivity: Sensitivity::Normal,
    }
}

/// A `Create` op for a draft of `kind` with `title` and topics.
pub fn create(kind: ItemKind, title: &str, topics: &[&str]) -> ChangeOp {
    let mut draft = ItemDraft::new(kind, title);
    draft.topics = topics.iter().map(|t| topic(t)).collect();
    ChangeOp::Create {
        draft,
        reason: "test".into(),
    }
}
