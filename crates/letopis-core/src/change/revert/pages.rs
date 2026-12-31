//! The page side of the revert: what an `UpdatePage` row touched on its page
//! — the op replayed on the row's before-image, the two page states compared on
//! [`PAGE_KEYS`] — and how an undo writes it back: the version is never restored and
//! the sensitivity never lowered. The shared [`Diff`](super::Diff), the time
//! truncation and the row report live in the parent module; the item side precedes in
//! [`super::items`].

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use crate::change::{ChangeOp, ChangeRecord, RunKind};
use crate::error::StoreError;
use crate::ids::PageId;
use crate::item::Sensitivity;
use crate::pages::{ArchiveBy, PageState};

use super::{Diff, as_later, newest, truncate_ts};

/// The page keys an undo can touch: the five a `UpdatePage` op can change.
/// Sensitivity is not among them — the write takes the stricter of the current and the
/// value being set, never lowers, and stays out of both checks.
const PAGE_KEYS: [&str; 5] = [
    "question",
    "sections",
    "archived",
    "archived_by",
    "refreshed_at",
];

/// The page's refresh time truncated to what the column keeps.
fn truncate_page(state: &mut PageState) {
    if let Some(at) = state.refreshed_at {
        state.refreshed_at = Some(truncate_ts(at));
    }
}

/// Who a page's `archived_by` is after an update (moved out of both stores'
/// apply so the replay and the apply derive it the same way): archiving in a user run
/// is the user's, archiving in any other run the dream's; an update that leaves the
/// flag alone keeps who archived it; un-archiving clears it.
pub fn derived_archive_by(
    archived: bool,
    was_archived: bool,
    current: Option<ArchiveBy>,
    run: RunKind,
) -> Option<ArchiveBy> {
    match (archived, was_archived) {
        (true, false) => Some(match run {
            RunKind::User => ArchiveBy::Owner,
            _ => ArchiveBy::Dream,
        }),
        (true, true) => current,
        (false, _) => None,
    }
}

/// The keys `record` touched on its page: the op replayed on the row's
/// before-image — question when `Some`, the sections, the archive flag, `archived_by`
/// derived as the apply derives it and the refresh time — the two page states compared
/// on [`PAGE_KEYS`]. A row without a before-image touches nothing; only `UpdatePage`
/// rows touch page keys.
pub fn page_touched(record: &ChangeRecord) -> Result<Vec<Diff>, StoreError> {
    let ChangeOp::UpdatePage {
        question,
        sections,
        archived,
        refreshed_at,
        ..
    } = &record.op
    else {
        return Ok(Vec::new());
    };
    let Some(before) = record.before.as_ref() else {
        return Ok(Vec::new());
    };
    let mut old: PageState = serde_json::from_value(before.clone())
        .map_err(|e| StoreError::Backend(format!("page before-image: {e}")))?;
    let mut new = old.clone();
    if let Some(question) = question {
        new.question = question.clone();
    }
    new.sections = sections.clone();
    new.archived_by = derived_archive_by(*archived, old.archived, old.archived_by, record.run_kind);
    new.archived = *archived;
    new.refreshed_at = *refreshed_at;
    // both sides truncated to what the column keeps.
    truncate_page(&mut old);
    truncate_page(&mut new);
    let old = page_object(&old)?;
    let new = page_object(&new)?;
    let mut out = Vec::new();
    for key in PAGE_KEYS {
        let old_value = old.get(key).cloned().unwrap_or(Value::Null);
        let new_value = new.get(key).cloned().unwrap_or(Value::Null);
        if old_value != new_value {
            out.push(Diff {
                key: key.to_string(),
                old: old_value,
                new: new_value,
            });
        }
    }
    Ok(out)
}

/// The page the row's undo writes: the current state with its touched keys
/// set from `new` to `old` (revert) or `old` to `new` (re-apply), `sensitivity` the
/// stricter of the current one and the value being set — a page never gets less strict
/// through undo — `version` current + 1 and `updated_at` at `at`, never restored.
/// `None` when no key changes — the row is still marked and mirrored. `later` holds
/// the page's later standing change rows, the store's query; the newest one is named
/// when the undo is blocked.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing change touched the same key, when a
/// touched key holds a value the undo never left, or when the version overflows.
/// Nothing of the whole undo is written then.
pub fn page_write(
    page: PageId,
    row: &ChangeRecord,
    current: &PageState,
    revert: bool,
    later: &[ChangeRecord],
    at: Timestamp,
) -> Result<Option<PageState>, StoreError> {
    // the current state's refresh time truncated to what the column
    // keeps, so the comparisons below agree with the database.
    let mut current = current.clone();
    truncate_page(&mut current);
    let diffs = page_touched(row)?;
    let later_diffs: Vec<Vec<Diff>> = later
        .iter()
        .map(page_touched)
        .collect::<Result<Vec<_>, _>>()?;
    // Check 1: a later standing change of the page that touched the same key blocks,
    // and the newest one is named. Sensitivity is out: it is not a touched key.
    let keys: Vec<&str> = diffs.iter().map(|d| d.key.as_str()).collect();
    let blocking: Vec<&ChangeRecord> = later
        .iter()
        .zip(&later_diffs)
        .filter(|(_, ds)| ds.iter().any(|d| keys.contains(&d.key.as_str())))
        .map(|(l, _)| l)
        .collect();
    if let Some(l) = newest(blocking) {
        return Err(StoreError::Changed {
            detail: format!("page {page} changed since by {}", l.id),
            later: Some(as_later(l)),
        });
    }
    // Check 2 and the plan: every touched key must hold a value the undo left —
    // the other side or the value being set — and then takes the value being set.
    let mut out = page_object(&current)?;
    let mut changed = false;
    for d in &diffs {
        let setting = if revert { &d.old } else { &d.new };
        let left = if revert { &d.new } else { &d.old };
        let current_value = out.get(d.key.as_str());
        if current_value != Some(left) && current_value != Some(setting) {
            return Err(StoreError::changed(format!(
                "page {page} key {} is not what the undo left",
                d.key
            )));
        }
        if current_value == Some(setting) {
            continue;
        }
        out.insert(d.key.clone(), setting.clone());
        changed = true;
    }
    // Sensitivity: the stricter of the current one and the value being set.
    let (old_sensitivity, new_sensitivity) = sensitivity_of(row, &current)?;
    let setting_sensitivity = if revert {
        old_sensitivity
    } else {
        new_sensitivity
    };
    let written = current.sensitivity.stricter(setting_sensitivity);
    if written != current.sensitivity {
        out.insert("sensitivity".to_string(), json!(written));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    let mut state: PageState = serde_json::from_value(Value::Object(out))
        .map_err(|e| StoreError::Backend(format!("write page: {e}")))?;
    state.version = current
        .version
        .checked_add(1)
        .ok_or_else(|| StoreError::Backend(format!("page {page} version overflowed")))?;
    state.updated_at = at;
    Ok(Some(state))
}

/// The sensitivity the row's change wrote and the one its before-image held.
fn sensitivity_of(
    row: &ChangeRecord,
    current: &PageState,
) -> Result<(Sensitivity, Sensitivity), StoreError> {
    let ChangeOp::UpdatePage { sensitivity, .. } = &row.op else {
        return Ok((current.sensitivity, current.sensitivity));
    };
    let old = match row.before.as_ref() {
        Some(before) => {
            serde_json::from_value::<PageState>(before.clone())
                .map_err(|e| StoreError::Backend(format!("page before-image: {e}")))?
                .sensitivity
        }
        None => current.sensitivity,
    };
    Ok((old, *sensitivity))
}

/// A page state as a JSON object.
fn page_object(state: &PageState) -> Result<Map<String, Value>, StoreError> {
    serde_json::to_value(state)
        .map_err(|e| StoreError::Backend(format!("serialize page state: {e}")))?
        .as_object()
        .cloned()
        .ok_or_else(|| StoreError::Backend("a page state is not a JSON object".into()))
}
