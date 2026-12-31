//! What `POST /v1/collect` stores: the desktop collector's passive records —
//! browser history, a folder index, AI-chat exports — batched up to 500 at a time. The
//! API crate parses the request and shapes JSON; the rules (limits, the duplicate-key
//! refusal, the sensitive-by-default storage) live here. No intake, no job, no model
//! call: a record is a copy of outside data, never the user's words.

use jiff::Timestamp;
use letopis_core::passive::{NewPassiveRecord, PassiveKind, UpsertCounts};
use serde::Deserialize;
use std::collections::HashSet;
use thiserror::Error;

use crate::deps::Deps;
use crate::error::EngineError;

/// The most records one batch may hold.
pub const MAX_RECORDS: usize = 500;
/// The longest a record's `key`, in characters.
pub const MAX_KEY_CHARS: usize = 500;
/// The longest a record's `title`, in characters.
pub const MAX_TITLE_CHARS: usize = 500;
/// The longest a record's `location`, in characters.
pub const MAX_LOCATION_CHARS: usize = 2000;
/// The longest a record's `text`, in characters.
pub const MAX_TEXT_CHARS: usize = 8000;
/// The most bytes a record's `meta` may hold.
pub const MAX_META_BYTES: usize = 4 * 1024;

/// Why a collect batch was not accepted.
#[derive(Debug, Error)]
pub enum CollectError {
    /// The request broke a rule; the text names the record index and field, for the client.
    #[error("{0}")]
    Invalid(String),
    /// Saving failed on our side.
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// One record as it arrived on the wire: every field is still text or JSON, so a check
/// can name the record index and field a 400 points at.
#[derive(Debug, Clone, Deserialize)]
pub struct WireRecord {
    /// The kind's wire text (`visit`, `file`, `chat`); checked by [`PassiveKind::from_wire`].
    pub kind: String,
    /// The collector's key for it, unique per (client, kind).
    pub key: String,
    /// The short label, when the collector has one.
    pub title: Option<String>,
    /// The URL or path it came from.
    pub location: Option<String>,
    /// The collected text.
    pub text: Option<String>,
    /// When it happened, RFC 3339.
    pub at: String,
    /// Extra structured data, a JSON object.
    pub meta: Option<serde_json::Value>,
}

/// Checks one batch of wire records and stores them for `client`. Every rule failure
/// names the record index and field (`records[1].at`); a duplicate (kind, key) within
/// the batch is refused by naming the second record. The store keys rows by
/// (client, kind, key): identical rows come back unchanged, changed ones updated.
///
/// # Errors
///
/// [`CollectError::Invalid`] when the batch breaks a rule; [`CollectError::Engine`]
/// when the store fails.
pub async fn collect(
    deps: &Deps,
    client: &str,
    records: &[WireRecord],
) -> Result<UpsertCounts, CollectError> {
    if records.is_empty() || records.len() > MAX_RECORDS {
        return Err(CollectError::Invalid(format!(
            "records must hold 1 to {MAX_RECORDS} entries, got {}",
            records.len()
        )));
    }
    let mut seen: HashSet<(PassiveKind, String)> = HashSet::with_capacity(records.len());
    let mut checked: Vec<NewPassiveRecord> = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let kind = PassiveKind::from_wire(&record.kind).ok_or_else(|| {
            CollectError::Invalid(format!("records[{index}].kind must be visit, file or chat"))
        })?;
        let key_chars = record.key.chars().count();
        if key_chars == 0 || key_chars > MAX_KEY_CHARS {
            return Err(CollectError::Invalid(format!(
                "records[{index}].key must be 1 to {MAX_KEY_CHARS} characters"
            )));
        }
        if !seen.insert((kind, record.key.clone())) {
            return Err(CollectError::Invalid(format!(
                "records[{index}] repeats the kind and key of an earlier record"
            )));
        }
        let title = check_length("title", &record.title, MAX_TITLE_CHARS, index)?;
        let location = check_length("location", &record.location, MAX_LOCATION_CHARS, index)?;
        let text = check_length("text", &record.text, MAX_TEXT_CHARS, index)?;
        let at = record
            .at
            .parse::<Timestamp>()
            .map_err(|_| CollectError::Invalid(format!("records[{index}].at must be RFC 3339")))?;
        let meta = check_meta(record.meta.as_ref(), index)?;
        checked.push(NewPassiveRecord {
            kind,
            key: record.key.clone(),
            title,
            location,
            text,
            at,
            meta,
        });
    }
    deps.store
        .upsert_passive(client, &checked, deps.clock.now())
        .await
        .map_err(EngineError::from)
        .map_err(CollectError::Engine)
}

/// An optional field within its character limit; empty when absent.
fn check_length(
    field: &str,
    value: &Option<String>,
    max: usize,
    index: usize,
) -> Result<String, CollectError> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let chars = value.chars().count();
    if chars > max {
        return Err(CollectError::Invalid(format!(
            "records[{index}].{field} must be at most {max} characters"
        )));
    }
    Ok(value.clone())
}

/// The optional `meta`: a JSON object within [`MAX_META_BYTES`], `{}` when absent.
fn check_meta(
    meta: Option<&serde_json::Value>,
    index: usize,
) -> Result<serde_json::Value, CollectError> {
    let Some(meta) = meta else {
        return Ok(serde_json::json!({}));
    };
    if !meta.is_object() {
        return Err(CollectError::Invalid(format!(
            "records[{index}].meta must be a JSON object"
        )));
    }
    let bytes = serde_json::to_vec(meta).map_err(|_| {
        CollectError::Invalid(format!("records[{index}].meta must be a JSON object"))
    })?;
    if bytes.len() > MAX_META_BYTES {
        return Err(CollectError::Invalid(format!(
            "records[{index}].meta must be at most {} KiB",
            MAX_META_BYTES / 1024
        )));
    }
    Ok(meta.clone())
}
