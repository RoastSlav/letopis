//! The item side of the revert: what an item change row touched — the op
//! replayed on the row's before-image, the two items serialized to JSON objects and
//! the keys whose values differ — and how an undo writes it back field-wise. The
//! shared [`Diff`](super::Diff), the time truncation and the row report live in the
//! parent module; the page side follows in [`super::pages`].

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use crate::change::{ChangeOp, ChangeRecord, apply_patch, merged_topics};
use crate::error::StoreError;
use crate::item::{Item, ItemStatus, Provenance, Sensitivity};

use super::{Diff, as_later, newest, truncate_time, truncate_ts};

/// The keys an undo never writes from a diff: they travel with the item, not the change.
const NEVER: [&str; 4] = ["id", "captures", "created_at", "updated_at"];

/// The keys that never block and are never lowered under newer work: when a
/// later standing change stands on the item, a current `Sensitive` / `Confirmed` stays
/// as it is — undoing the raise would leave private text on a Normal item; the user
/// can still lower the level with their own action. In every other case the value being
/// set is written. Checks 1 and 2 leave them out.
const PROTECTED: [&str; 2] = ["sensitivity", "provenance"];

/// The item's sub-second times truncated to what the columns keep: only
/// `due_time` carries a fraction a patch can set — `due`, `acquired` and `warranty_until`
/// are dates, and `created_at`/`updated_at` are bookkeeping the diff never touches.
fn truncate_item(item: &mut Item) {
    if let Some(time) = item.due_time {
        item.due_time = Some(truncate_time(time));
    }
}

/// The keys `record` touched, with the values before and after it, in the item's field
/// order. A `Create` touches only `status`: removed comes back, the created status goes
/// out. Every other operation that touches no item field — links, collections,
/// `DropEvidence`, pages, the user marker — touches nothing. A row without a
/// before-image (written by older code) touches nothing: the replay cannot see what it
/// changed, and the undo leaves that field.
pub fn touched(record: &ChangeRecord) -> Result<Vec<Diff>, StoreError> {
    match &record.op {
        ChangeOp::Create { draft, .. } => Ok(vec![Diff {
            key: "status".to_string(),
            old: json!(ItemStatus::Removed.as_str()),
            new: json!(draft.status.unwrap_or_else(|| draft.kind.default_status())),
        }]),
        ChangeOp::Update { patch, .. } => replay(record.before.as_ref(), |item| {
            apply_patch(item, patch, &[]).map(|_| ())
        }),
        ChangeOp::Remove { .. } => replay(record.before.as_ref(), |item| {
            item.status = ItemStatus::Removed;
            Ok(())
        }),
        ChangeOp::MergeTopics { from, into, .. } => replay(record.before.as_ref(), |item| {
            item.topics = merged_topics(&item.topics, from, into);
            Ok(())
        }),
        _ => Ok(Vec::new()),
    }
}

/// The item the row's undo writes: the current item with its touched keys set from
/// `new` to `old` (revert) or from `old` to `new` (re-apply) and `updated_at` at `at`,
/// or `None` when the row changes no key — it is still marked and mirrored. `later`
/// holds the item's later standing change rows, the store's query; the newest one is
/// named when the undo is blocked.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing change touched the same field, when a
/// touched field holds a value the undo never left (a log row of older code, or a redo
/// of a later change before the earlier one), or when the written item fails
/// [`Item::validate`] — a later change made the combination impossible. Nothing of the
/// whole undo is written then.
pub fn write(
    row: &ChangeRecord,
    current: &Item,
    revert: bool,
    later: &[ChangeRecord],
    at: Timestamp,
) -> Result<Option<Item>, StoreError> {
    // the item's sub-second times truncated to what the columns keep,
    // so the comparisons below agree with the database.
    let mut current = current.clone();
    truncate_item(&mut current);
    let diffs = touched(row)?;
    let later_diffs: Vec<Vec<Diff>> = later.iter().map(touched).collect::<Result<Vec<_>, _>>()?;
    refuse_later_change(row, &current, &diffs, later, &later_diffs)?;
    let mut out = object(&current)?;
    let protect = later_diffs.iter().any(|ds| !ds.is_empty());
    let mut plan: Vec<(String, Value)> = Vec::new();
    for d in &diffs {
        let setting = if revert { &d.old } else { &d.new };
        if is_protected(&d.key) {
            // Never blocked, and never lowered under newer work: with a later standing
            // change on the item, a current `Sensitive` / `Confirmed` stays as it is;
            // every other case writes the value being set.
            if protect && out.get(&d.key) == Some(&protected_value(&d.key)) {
                continue;
            }
            if out.get(&d.key) == Some(setting) {
                continue;
            }
            plan.push((d.key.clone(), setting.clone()));
            continue;
        }
        let left = if revert { &d.new } else { &d.old };
        let current_value = out.get(&d.key);
        if current_value != Some(left) && current_value != Some(setting) {
            return Err(StoreError::changed(format!(
                "item {} key {} is not what the undo left",
                current.id, d.key
            )));
        }
        if current_value == Some(setting) {
            continue;
        }
        plan.push((d.key.clone(), setting.clone()));
    }
    // dormant_since is derived from dormant: never a diff key — it never
    // blocks (check 1) and is never compared (check 2); the side `dormant` lands on
    // gives it (rule, below).
    let dormant = dormant_setting(row, revert)?;
    if plan.is_empty() && dormant.is_none() {
        return Ok(None);
    }
    for (key, value) in plan {
        out.insert(key, value);
    }
    if let Some(setting) = dormant {
        out.insert("dormant_since".to_string(), setting);
    }
    let mut item: Item = serde_json::from_value(Value::Object(out))
        .map_err(|e| StoreError::Backend(format!("write item: {e}")))?;
    if let Err(e) = item.validate() {
        // The validation messages are structural — field names, counts, enum names —
        // they never quote the user's text, so they ride in the detail.
        return Err(StoreError::Changed {
            detail: format!("item {} does not validate after the undo: {e}", current.id),
            later: newest(later.iter()).map(as_later),
        });
    }
    item.updated_at = at;
    Ok(Some(item))
}

/// The value `dormant_since` takes when undo or a re-apply lands `dormant`:
/// derived, never a diff key — it never blocks and is never compared. The side
/// `dormant` lands on gives it: the before-image's own `dormant_since`, its
/// `updated_at` when the image is old and has none, the row's time
/// for a re-apply of a put-aside, `null` for a wake. `None` (stay) when the row does
/// not change `dormant` or has no before-image.
fn dormant_setting(row: &ChangeRecord, revert: bool) -> Result<Option<Value>, StoreError> {
    let Some(before) = row.before.as_ref() else {
        return Ok(None);
    };
    let old: Item = serde_json::from_value(before.clone())
        .map_err(|e| StoreError::Backend(format!("before-image: {e}")))?;
    let new_dormant = match &row.op {
        ChangeOp::Update { patch, .. } => {
            let mut new = old.clone();
            apply_patch(&mut new, patch, &[])?;
            new.dormant
        }
        _ => return Ok(None),
    };
    if old.dormant == new_dormant {
        return Ok(None);
    }
    let setting = if revert {
        if old.dormant {
            json!(truncate_ts(old.dormant_since.unwrap_or(old.updated_at)))
        } else {
            Value::Null
        }
    } else if new_dormant {
        json!(truncate_ts(row.at))
    } else {
        Value::Null
    };
    Ok(Some(setting))
}

/// Check 1: a later standing change whose touched keys meet the row's blocks
/// the undo, and for a `Create` any later standing change with a non-empty touched set
/// counts. The newest one is named. The protection keys never block — they are left out
/// of both sides.
fn refuse_later_change(
    row: &ChangeRecord,
    current: &Item,
    diffs: &[Diff],
    later: &[ChangeRecord],
    later_diffs: &[Vec<Diff>],
) -> Result<(), StoreError> {
    if diffs.is_empty() {
        return Ok(());
    }
    let is_create = matches!(row.op, ChangeOp::Create { .. });
    let keys: Vec<&str> = diffs
        .iter()
        .map(|d| d.key.as_str())
        .filter(|k| !is_protected(k))
        .collect();
    let blocking: Vec<&ChangeRecord> = later
        .iter()
        .zip(later_diffs)
        .filter(|(_, ds)| {
            let touched: Vec<&str> = ds
                .iter()
                .map(|d| d.key.as_str())
                .filter(|k| !is_protected(k))
                .collect();
            if is_create {
                !touched.is_empty()
            } else {
                touched.iter().any(|k| keys.contains(k))
            }
        })
        .map(|(l, _)| l)
        .collect();
    if let Some(l) = newest(blocking) {
        return Err(StoreError::Changed {
            detail: format!("item {} changed since by {}", current.id, l.id),
            later: Some(as_later(l)),
        });
    }
    Ok(())
}

/// Replays `apply` on the row's before-image and diffs the two items.
fn replay(
    before: Option<&Value>,
    apply: impl FnOnce(&mut Item) -> Result<(), StoreError>,
) -> Result<Vec<Diff>, StoreError> {
    let Some(before) = before else {
        return Ok(Vec::new());
    };
    let mut old: Item = serde_json::from_value(before.clone())
        .map_err(|e| StoreError::Backend(format!("before-image: {e}")))?;
    let mut new = old.clone();
    apply(&mut new)?;
    // both sides truncated to what the columns keep.
    truncate_item(&mut old);
    truncate_item(&mut new);
    diff(&old, &new)
}

/// The keys whose values differ between the two items; a missing key equals `null`.
fn diff(old: &Item, new: &Item) -> Result<Vec<Diff>, StoreError> {
    let old = object(old)?;
    let new = object(new)?;
    let mut out = Vec::new();
    for (key, old_value) in &old {
        if NEVER.contains(&key.as_str()) {
            continue;
        }
        let new_value = new.get(key).unwrap_or(&Value::Null);
        if old_value != new_value {
            out.push(Diff {
                key: key.clone(),
                old: old_value.clone(),
                new: new_value.clone(),
            });
        }
    }
    Ok(out)
}

/// An item as a JSON object.
fn object(item: &Item) -> Result<Map<String, Value>, StoreError> {
    serde_json::to_value(item)
        .map_err(|e| StoreError::Backend(format!("serialize item: {e}")))?
        .as_object()
        .cloned()
        .ok_or_else(|| StoreError::Backend("an item is not a JSON object".into()))
}

/// Whether `key` is a protection key.
fn is_protected(key: &str) -> bool {
    PROTECTED.contains(&key)
}

/// The value a protection key keeps under newer work.
fn protected_value(key: &str) -> Value {
    match key {
        "sensitivity" => json!(Sensitivity::Sensitive),
        _ => json!(Provenance::Confirmed),
    }
}
