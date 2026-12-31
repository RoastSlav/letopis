//! Key-value bookkeeping the morning message parts share: the dated
//! `kv` keys they keep a bounded number of.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::civil::Date;
use letopis_core::ids::RunId;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Keeps the newest `keep` keys under `prefix` whose last `:`-segment is a date: the
/// keys are sorted by that date and the oldest dropped; keys without a parsable date
/// are left alone. A store failure is logged with `list_err` / `delete_err` and never
/// fatal — bookkeeping that fails must not stop the morning message.
pub(crate) async fn prune_dated_keys(
    deps: &Deps,
    prefix: &str,
    keep: usize,
    list_err: &'static str,
    delete_err: &'static str,
) {
    let keys = match deps.store.kv_keys(prefix).await {
        Ok(keys) => keys,
        Err(e) => {
            tracing::warn!(error = %e, "{list_err}");
            return;
        }
    };
    if keys.len() <= keep {
        return;
    }
    let mut dated: Vec<(Date, String)> = Vec::new();
    for key in keys {
        let Some(date) = key
            .rsplit(':')
            .next()
            .and_then(|date| Date::from_str(date).ok())
        else {
            continue;
        };
        dated.push((date, key));
    }
    dated.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let drop = dated.len().saturating_sub(keep);
    for (_, key) in dated.into_iter().take(drop) {
        if let Err(e) = deps.store.kv_delete(&key).await {
            tracing::warn!(error = %e, key, "{delete_err}");
        }
    }
}

/// The `kv` key prefix of the tidy notes: `tidy:note:<local date>`.
pub(crate) const TIDY_NOTE_PREFIX: &str = "tidy:note:";
/// How many newest tidy notes are kept, like the night reports.
const RETAINED_TIDY_NOTES: usize = 14;

/// What the nightly tidy pass tells the next morning: its run (for the Undo button),
/// the counts line and the capped detail lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TidyNote {
    /// The tidy run the note is about.
    pub run: RunId,
    /// The counts: only the segments that happened, joined with ` · `.
    pub header: String,
    /// The first detail lines, each already capped.
    pub details: Vec<String>,
    /// How many detail lines were left out.
    pub more: usize,
}

/// Stores the tidy `note` under `tidy:note:<date>` and keeps the newest 14. A failure
/// is logged, not fatal: the run is in the change log either way.
pub(crate) async fn save_tidy_note(deps: &Deps, date: Date, note: &TidyNote) {
    let key = format!("{TIDY_NOTE_PREFIX}{date}");
    let value = match serde_json::to_value(note) {
        Ok(value) => value,
        Err(e) => {
            tracing::warn!(error = %e, "the tidy note cannot be serialized");
            return;
        }
    };
    if let Err(e) = deps.store.kv_set(&key, &value).await {
        tracing::warn!(error = %e, key, "could not store the tidy note");
        return;
    }
    prune_dated_keys(
        deps,
        TIDY_NOTE_PREFIX,
        RETAINED_TIDY_NOTES,
        "could not list the tidy notes",
        "could not delete an old tidy note",
    )
    .await;
}

/// The tidy note stored for `date`, `None` when there is none or it cannot be read
/// (logged). A store failure travels.
///
/// # Errors
///
/// [`EngineError::Store`] when the kv read fails.
pub(crate) async fn load_tidy_note(
    deps: &Deps,
    date: Date,
) -> Result<Option<TidyNote>, EngineError> {
    let key = format!("{TIDY_NOTE_PREFIX}{date}");
    let Some(value) = deps.store.kv_get(&key).await? else {
        return Ok(None);
    };
    match serde_json::from_value::<TidyNote>(value) {
        Ok(note) => Ok(Some(note)),
        Err(e) => {
            tracing::warn!(error = %e, key, "the tidy note cannot be read; it is skipped");
            Ok(None)
        }
    }
}
