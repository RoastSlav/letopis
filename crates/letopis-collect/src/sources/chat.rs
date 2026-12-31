//! The pieces the three chat export readers share: the collect record, the
//! wire key, the time helpers and the streaming top-level-array reader. One record per
//! owner message, `kind = "chat"`; assistant replies are never stored.

use std::fs::File;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserializer as _; // the trait method `.deserialize_seq`, called anonymously
use serde::de::{DeserializeOwned, SeqAccess, Visitor};
use serde_json::{Deserializer, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::upload::WireRecord;

/// The longest a record's wire key, in bytes; longer keys hash-suffix (X1's limit).
pub const MAX_KEY_BYTES: usize = 500;
/// The longest a record's title, in chars (X1's limit).
pub const MAX_TITLE_CHARS: usize = 500;
/// The longest a record's text, in chars (X1's limit).
pub const MAX_TEXT_CHARS: usize = 8_000;
/// The hash prefix length (hex chars) a long key carries after `#`.
const HASH_PREFIX_CHARS: usize = 16;

/// Why a chat export read failed. No variant carries export content: the readers skip
/// unknown shapes, and a syntax error keeps only serde's message.
#[derive(Debug, Error)]
pub enum ChatError {
    /// An export file could not be opened or read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A file is not valid JSON; the message is serde's, never the input.
    #[error("{} is not valid JSON: {message}", path.display())]
    BadJson {
        /// The path involved.
        path: PathBuf,
        /// The parse error's message.
        message: String,
    },
}

/// One owner message as a collect record: `kind = "chat"`, keyed per source.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRecord {
    /// The wire key: `chatgpt:<conv>:<node>` / `claude:<conv>:<msg>` /
    /// `discord:<channel>:<message>`, hash-suffixed past 500 bytes.
    pub key: String,
    /// The conversation title (or channel name), clamped to 500 chars.
    pub title: Option<String>,
    /// The source: `chatgpt`, `claude.ai` or `discord`.
    pub location: String,
    /// The message text, cut to 8,000 chars.
    pub text: String,
    /// The message time as RFC 3339.
    pub at: String,
    /// `{"source": ..., "conversation": ...}`.
    pub meta: Value,
}

impl WireRecord for ChatRecord {
    /// The record as the hub's wire format sees it: the collect fields only.
    fn wire(&self) -> Value {
        json!({
            "kind": "chat",
            "key": self.key,
            "title": self.title,
            "location": self.location,
            "text": self.text,
            "at": self.at,
            "meta": self.meta,
        })
    }
}

/// What one read achieved: counts only — never content.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    /// Units seen: conversations (ChatGPT, Claude) or channels (Discord).
    pub units: usize,
    /// Records pushed into the sink.
    pub records: usize,
    /// Units skipped: unknown shape, no usable id, null `current_node`.
    pub skipped: usize,
    /// Message rows skipped: wrong shape (Discord rows, CSV lines too short).
    pub skipped_rows: usize,
    /// Messages skipped: no usable time after every fallback.
    pub skipped_no_time: usize,
}

/// One chat record from the raw pieces: the key hash-suffixes past 500 bytes, the
/// title cuts to 500 chars, the text to 8,000, and meta carries the source and the
/// conversation.
pub fn record(
    raw_key: &str,
    title: Option<&str>,
    location: &str,
    text: &str,
    at: &str,
    source: &str,
    conversation: &str,
) -> ChatRecord {
    ChatRecord {
        key: wire_key(raw_key),
        title: title.map(|title| clamp_chars(title, MAX_TITLE_CHARS)),
        location: location.to_string(),
        text: clamp_chars(text, MAX_TEXT_CHARS),
        at: at.to_string(),
        meta: json!({ "source": source, "conversation": conversation }),
    }
}

/// Cuts `text` to at most `max` chars, on a char boundary.
pub fn clamp_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// Cuts `text` to at most `max` bytes, back to the previous char boundary.
pub(crate) fn clamp_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The wire key: the raw key as-is up to 500 bytes; a longer key keeps a cut prefix
/// plus `#` and a 16-hex-char hash prefix of the full key, staying unique.
pub fn wire_key(raw: &str) -> String {
    if raw.len() <= MAX_KEY_BYTES {
        return raw.to_string();
    }
    let hash = Sha256::digest(raw.as_bytes());
    let prefix: String = hash
        .iter()
        .take(HASH_PREFIX_CHARS / 2)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let keep = MAX_KEY_BYTES - 1 - prefix.len();
    format!("{}#{prefix}", clamp_bytes(raw, keep))
}

/// Unix seconds (ChatGPT timestamps) as an RFC 3339 string; out of range is `None`.
pub fn unix_secs_to_at(secs: f64) -> Option<String> {
    if !secs.is_finite() {
        return None;
    }
    // The `as` cast saturates; `from_second` refuses anything out of its range.
    let secs = secs.trunc() as i64;
    Timestamp::from_second(secs).ok().map(|at| at.to_string())
}

/// A timestamp text as RFC 3339: the text itself, else a naive `YYYY-MM-DD HH:MM:SS`
/// read as UTC (old Discord CSV packages carry naive times).
pub fn timestamp_to_at(text: &str) -> Option<String> {
    if let Ok(at) = text.parse::<Timestamp>() {
        return Some(at.to_string());
    }
    let naive = format!("{}+00:00", text.replace(' ', "T"));
    naive.parse::<Timestamp>().ok().map(|at| at.to_string())
}

/// The text of the string parts joined with newlines; dict parts (images) are skipped.
pub fn join_string_parts(parts: &[Value]) -> String {
    parts
        .iter()
        .filter_map(|part| part.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The outcome of [`stream_array`]: records pushed and elements skipped.
#[derive(Debug, Default, PartialEq)]
pub struct StreamOutcome {
    /// How many records were pushed through the sink.
    pub records: usize,
    /// How many array elements were skipped for a wrong shape.
    pub skipped: usize,
}

/// Streams one top-level JSON array at `path`, one element at a time: each element is
/// parsed as `Value`, then as `T` (`from_value`). A wrong-shaped element is counted
/// `skipped` and never reaches `process`; a JSON syntax error aborts the file with
/// [`ChatError::BadJson`]; a sink error stops the read and its error is returned —
/// it wins over anything the parser sees after the break. Nothing of the whole array
/// is held: one element at a time.
///
/// # Errors
///
/// [`ChatError::Io`] when the file cannot be opened, [`ChatError::BadJson`] on a
/// syntax error, and the sink's error when the sink stops.
pub fn stream_array<T, P, S>(path: &Path, process: P, sink: S) -> Result<StreamOutcome, ChatError>
where
    T: DeserializeOwned,
    P: FnMut(T, &mut CountSink<S>) -> Result<(), ChatError>,
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    let file = File::open(path).map_err(|source| ChatError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut state = ArrayState {
        process,
        sink: CountSink::new(sink),
        skipped: 0,
        stopped: None,
    };
    {
        let visitor = RefVisitor::<T, _, _>::new(&mut state);
        let parsed = Deserializer::from_reader(file).deserialize_seq(visitor);
        // The sink's error wins over whatever the parser sees afterwards: once the
        // visitor broke out early, `end_seq` fails on the remaining elements, and
        // that failure must not turn into "not valid JSON".
        if let Some(error) = state.stopped {
            return Err(error);
        }
        parsed.map_err(|error| ChatError::BadJson {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    }
    Ok(StreamOutcome {
        records: state.sink.records,
        skipped: state.skipped,
    })
}

/// Wraps a record sink and counts the records pushed through it.
pub struct CountSink<S> {
    inner: S,
    records: usize,
}

impl<S> CountSink<S>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    /// Wraps `inner`.
    pub fn new(inner: S) -> Self {
        Self { inner, records: 0 }
    }

    /// Pushes one record: counts it, forwards it to `inner`.
    pub fn push(&mut self, record: ChatRecord) -> Result<(), ChatError> {
        self.records += 1;
        (self.inner)(record)
    }

    /// How many records were pushed through.
    pub fn records(&self) -> usize {
        self.records
    }
}

/// Reads one export file of conversations of shape `C`: each conversation's records
/// come through `records` into the counting sink. A wrong-shaped conversation is
/// skipped and counted by `records`, a syntax error aborts the file
/// ([`ChatError::BadJson`]), records already pushed stay.
///
/// # Errors
///
/// As [`stream_array`].
pub(crate) fn read_file<C, S, R>(path: &Path, sink: S, mut records: R) -> Result<Summary, ChatError>
where
    C: DeserializeOwned,
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
    R: FnMut(&C, &mut CountSink<S>, &mut Summary) -> Result<(), ChatError>,
{
    let mut summary = Summary::default();
    let outcome = stream_array::<C, _, _>(
        path,
        |conversation, count_sink| {
            summary.units += 1;
            records(&conversation, count_sink, &mut summary)
        },
        sink,
    )?;
    summary.records += outcome.records;
    summary.skipped += outcome.skipped;
    Ok(summary)
}

/// The mutable read state the visitor writes into: the `process` closure, the counting
/// sink, the skip count and a stopped-by-sink error.
struct ArrayState<P, S> {
    process: P,
    sink: CountSink<S>,
    skipped: usize,
    stopped: Option<ChatError>,
}

/// The visitor of [`stream_array`]: borrows the state mutably, so the outcome is
/// readable after `deserialize` returns. `PhantomData` carries `T`, which the
/// `from_value` call uses but no field holds.
struct RefVisitor<'a, T, P, S> {
    state: &'a mut ArrayState<P, S>,
    marker: PhantomData<fn() -> T>,
}

impl<'a, T, P, S> RefVisitor<'a, T, P, S> {
    /// Borrows `state` for the visit.
    fn new(state: &'a mut ArrayState<P, S>) -> Self {
        Self {
            state,
            marker: PhantomData,
        }
    }
}

impl<'de, 'a, T, P, S> Visitor<'de> for RefVisitor<'a, T, P, S>
where
    T: DeserializeOwned,
    P: FnMut(T, &mut CountSink<S>) -> Result<(), ChatError>,
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(value) = seq.next_element::<Value>()? {
            let item = match serde_json::from_value::<T>(value) {
                Ok(item) => item,
                Err(_) => {
                    self.state.skipped += 1;
                    continue;
                }
            };
            if let Err(error) = (self.state.process)(item, &mut self.state.sink) {
                self.state.stopped = Some(error);
                break;
            }
        }
        Ok(())
    }
}

/// Reads `path` into the records and the summary through the caller module's own
/// `read_file` wrapper — the call is unqualified, so `use super::*` in the test
/// module picks the wrapper under test, and a broken wrapper fails these tests.
/// Test-only: the sink is a closure, and a closure's type cannot be named in a
/// bound, so the helper is a macro whose types are the call site's.
#[cfg(test)]
macro_rules! collect {
    ($path:expr) => {{
        let mut records: Vec<$crate::sources::chat::ChatRecord> = Vec::new();
        let summary = read_file($path, |record| {
            records.push(record);
            Ok(())
        })
        .expect("read");
        (summary, records)
    }};
}

#[cfg(test)]
pub(crate) use collect;
