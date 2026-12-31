//! What the saved passive history answers: one search over the records the
//! collector saved — browser visits, a folder index, AI-chat exports — shared by the
//! `look_up_history` tool, `GET /v1/history` and the MCP `letopis_history`. The words
//! are the query split on whitespace and checked for at least one letter or digit
//! (structural: no words are read from a question); the dates are the `since`/`until`
//! days, validated by [`crate::tools::window`]. Records are sensitive: only
//! a trusted client reads them, and an untrusted one gets nothing without the store
//! being asked.

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use letopis_core::item::Sensitivity;
use letopis_core::passive::{PassiveKind, PassiveQuery, query_words};
use serde_json::json;

use super::{fence_safe, visible_record};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::tools::window;

/// The default and the bounds a history `limit` is clamped to.
const LIMIT_DEFAULT: u32 = 10;
const LIMIT_RANGE: (u32, u32) = (1, 20);
/// The bounds of a history query, in characters.
const QUERY_RANGE: (usize, usize) = (1, 500);
/// The text of a record on a line is cut to this many characters.
const TEXT_CHARS: usize = 200;

/// A history request, as the tool, the API and MCP parsed it.
#[derive(Debug, Clone)]
pub struct HistoryRequest {
    /// The words to look for: split on whitespace, trimmed, 1-500 characters.
    pub query: String,
    /// Only this kind (`visit`, `file`, `chat`); `None` is every kind.
    pub kind: Option<String>,
    /// Only records on or after this local day (`YYYY-MM-DD`).
    pub since: Option<String>,
    /// Only records on or before this local day (`YYYY-MM-DD`).
    pub until: Option<String>,
    /// At most this many records (default 10, clamped 1-20).
    pub limit: Option<u32>,
}

/// One record as the answer shows it.
#[derive(Debug, Clone)]
pub struct HistoryRecord {
    /// Its kind.
    pub kind: PassiveKind,
    /// When it happened.
    pub at: Timestamp,
    /// Its short label, trimmed.
    pub title: String,
    /// Its URL or path, trimmed.
    pub location: String,
    /// Its collected text.
    pub text: String,
    /// Its sensitivity: always `Sensitive`.
    pub sensitivity: Sensitivity,
}

/// The one line the tool and MCP show for a record: `<kind> <day> · <title> ·
/// <location> · <text>`. The text is cut to [`TEXT_CHARS`] characters, whitespace is
/// collapsed to single spaces, the day is the record's `at` in `tz`, and any
/// `</letopis-` is written safe so a record cannot close a block from the inside.
#[must_use]
pub fn history_line(record: &HistoryRecord, tz: &TimeZone) -> String {
    let day = record.at.to_zoned_datetime(tz.clone()).date();
    let text: String = record
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(TEXT_CHARS)
        .collect();
    fence_safe(&format!(
        "{} {} · {} · {} · {}",
        record.kind,
        day,
        collapse(&record.title),
        collapse(&record.location),
        text
    ))
}

/// Whitespace collapsed to single spaces, trimmed.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Searches the saved passive history for `request`: the words match the title and the
/// text (never the location), more matched words first, ties newest `at` first; `kind`
/// and the `since`/`until` days (inclusive, validated by [`crate::tools::window`])
/// narrow. An untrusted client gets nothing and the store is never asked — records are
/// `Sensitive`, so an empty answer cannot probe what exists.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the query is empty, holds no letter or digit, is over
/// its characters, the kind is unknown or a date is malformed; [`EngineError::Store`]
/// when the store cannot be read.
pub async fn history(
    deps: &Deps,
    trusted: bool,
    request: HistoryRequest,
) -> Result<Vec<HistoryRecord>, EngineError> {
    let query = request.query.trim();
    let chars = query.chars().count();
    if chars < QUERY_RANGE.0 || chars > QUERY_RANGE.1 {
        return Err(EngineError::Invalid(format!(
            "query must be {} to {} characters",
            QUERY_RANGE.0, QUERY_RANGE.1
        )));
    }
    // The store re-splits every word on non-alphanumerics, so a punctuation-only query
    // (`...`, `—`, `!!!`) would reach it with no words and answer with the newest
    // records unfiltered: refuse it here, before the store is asked.
    let words = query_words(
        &query
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>(),
    );
    if words.is_empty() {
        return Err(EngineError::Invalid(
            "query needs at least one letter or digit".to_string(),
        ));
    }
    let kind =
        match request.kind.as_deref() {
            None => None,
            Some(wire) => Some(PassiveKind::from_wire(wire.trim()).ok_or_else(|| {
                EngineError::Invalid("kind must be visit, file or chat".to_string())
            })?),
        };
    let window = window::parse(
        &json!({ "since": request.since, "until": request.until }),
        deps.clock.now(),
        &deps.clock.time_zone(),
    )
    .map_err(EngineError::Invalid)?;
    if !trusted {
        return Ok(Vec::new());
    }
    let limit = request
        .limit
        .unwrap_or(LIMIT_DEFAULT)
        .clamp(LIMIT_RANGE.0, LIMIT_RANGE.1);
    // The window's `until` is exclusive (the start of the day after): the store's
    // bound is inclusive, so the last nanosecond of the `until` day.
    let until = window
        .as_ref()
        .and_then(|win| win.until)
        .and_then(|until| until.checked_sub(SignedDuration::from_nanos(1)).ok());
    let found = deps
        .store
        .search_passive(&PassiveQuery {
            words,
            kind,
            since: window.as_ref().and_then(|win| win.since),
            until,
            limit,
        })
        .await
        .map_err(EngineError::from)?;
    Ok(found
        .into_iter()
        .filter(|record| visible_record(record, trusted))
        .map(|record| HistoryRecord {
            kind: record.kind,
            at: record.at,
            title: record.title.trim().to_string(),
            location: record.location.trim().to_string(),
            text: record.text,
            sensitivity: record.sensitivity,
        })
        .collect())
}
