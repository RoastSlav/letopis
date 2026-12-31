//! The run page's changed-field lines (7, split out of [`super::rows`]):
//! at most [`FIELD_LINES_MAX`] "Label: old → new" lines per update row, from the
//! patch and its before image. Body reads "Details changed" without values;
//! project and person read the items' titles only when every id was read and
//! the session shows it; url stays text; recurrence reads in the words of the
//! item page; the engine's marks stand in no line.

use std::str::FromStr;

use letopis_core::change::{ChangeOp, ChangeRecord, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::repeat::Repeat;
use serde_json::Value;

use crate::fmt;
use crate::labels;
use crate::pages::sens;

use super::rows::RowContext;

/// The value characters a changed-field line shows.
const FIELD_CHARS: usize = 80;

/// The changed-field lines an update row shows at most.
const FIELD_LINES_MAX: usize = 3;

/// A missing side of a changed-field line reads as this.
const NONE_TEXT: &str = "—";

/// The changed-field lines of an update: at most
/// [`FIELD_LINES_MAX`] "Label: old → new" lines in [`ItemPatch`]'s own order,
/// from the patch and its before image, and no line where old and new are the
/// same. An undo row shows none: its image is the state just before the undo,
/// so its lines would say the opposite of what the undo did.
pub(super) fn field_lines(record: &ChangeRecord, ctx: &RowContext<'_>) -> Vec<String> {
    let ChangeOp::Update { patch, .. } = &record.op else {
        return Vec::new();
    };
    if record.undoes_change.is_some() || record.run_kind == RunKind::Undo {
        return Vec::new();
    }
    let op_json = serde_json::to_value(&record.op).unwrap_or_default();
    let patch_json = op_json.get("patch").cloned().unwrap_or_default();
    // The one answer (6): the uncut values against the image —
    // the sentence reads the same answer.
    let changed = labels::changed_fields(patch, record.before.as_ref());
    let mut lines = Vec::new();
    for (field, set) in labels::patch_fields(patch, false) {
        if !set || !changed.contains(&field) {
            continue;
        }
        if lines.len() == FIELD_LINES_MAX {
            break;
        }
        // The value by variant, never by position (7).
        match field_line(field, &patch_json, record.before.as_ref(), ctx) {
            FieldLine::Fixed(text) => lines.push((*text).to_string()),
            FieldLine::Skip => {}
            FieldLine::Values(old, new) => lines.push(format!(
                "{}: {} → {}",
                field.label(),
                old.as_deref().unwrap_or(NONE_TEXT),
                new.as_deref().unwrap_or(NONE_TEXT)
            )),
        }
    }
    lines
}

/// One field's line (7): the value by variant, never by position
/// — one exhaustive match on [`labels::PatchField`], so a reorder cannot show
/// a wrong value and still compile. Sensitivity reads no line: the sentence
/// carries it, and the levels are the sensitive part.
fn field_line(
    field: labels::PatchField,
    patch: &Value,
    before: Option<&Value>,
    ctx: &RowContext<'_>,
) -> FieldLine {
    let old = |key: &str| old_text(before, key);
    let new = |key: &str| new_text(patch, key);
    let kind_label = |value: Option<&Value>| label_of(value, kind_word);
    let status_label = |value: Option<&Value>| label_of(value, status_word);
    let old_value = |key: &str| before.and_then(|before| before.get(key));
    match field {
        labels::PatchField::Kind => {
            FieldLine::Values(kind_label(old_value("kind")), kind_label(patch.get("kind")))
        }
        labels::PatchField::Title => FieldLine::Values(old("title"), new("title")),
        labels::PatchField::Details => FieldLine::Fixed("Details changed"),
        labels::PatchField::Link => FieldLine::Values(old("url"), new("url")),
        labels::PatchField::Price => FieldLine::Values(old("price"), new("price")),
        labels::PatchField::Status => FieldLine::Values(
            status_label(old_value("status")),
            status_label(patch.get("status")),
        ),
        labels::PatchField::Strength => FieldLine::Values(old("strength"), new("strength")),
        labels::PatchField::Due => due_line(patch, before),
        labels::PatchField::Acquired => FieldLine::Values(old("acquired"), new("acquired")),
        labels::PatchField::WarrantyEnd => {
            FieldLine::Values(old("warranty_until"), new("warranty_until"))
        }
        labels::PatchField::Recurrence => repeat_line(patch.get("repeat"), old_value("repeat")),
        labels::PatchField::WaitingOn => FieldLine::Values(old("waiting_on"), new("waiting_on")),
        labels::PatchField::Aliases => FieldLine::Values(old("aliases"), new("aliases")),
        labels::PatchField::Project => ref_line(patch.get("project"), before, "project", ctx),
        labels::PatchField::Person => ref_line(patch.get("person"), before, "person", ctx),
        labels::PatchField::Topics => FieldLine::Values(old("topics"), new("topics")),
        labels::PatchField::WhoMaySeeIt => FieldLine::Skip,
    }
}

/// One field's line: the two values' texts, a fixed text without
/// values, or nothing when the ids the line would name cannot be read.
enum FieldLine {
    /// "Label: old → new"; `None` is a missing value, shown as [`NONE_TEXT`].
    Values(Option<String>, Option<String>),
    /// A fixed text, without values: body's "Details changed".
    Fixed(&'static str),
    /// No line: an id the line would name cannot be read or shown.
    Skip,
}

/// The Due line (5): the old side is the old date with the OLD
/// time; the new side reads its keys — `due` absent keeps the old date, `null`
/// clears it; `due_time` absent keeps the old time, `null` clears it; a
/// cleared date clears the time too. Each side shows date and time when there
/// is one — "Due: 2026-12-08 10:00 → 2026-12-11 14:30".
fn due_line(patch: &Value, before: Option<&Value>) -> FieldLine {
    let old_date = before
        .and_then(|before| before.get("due"))
        .and_then(value_text);
    let old_time = before
        .and_then(|before| before.get("due_time"))
        .and_then(|value| time_text(Some(value)));
    let new_date = match patch.get("due") {
        None => old_date.clone(),
        Some(Value::Null) => None,
        Some(value) => value_text(value),
    };
    let new_time = if new_date.is_none() {
        None
    } else {
        match patch.get("due_time") {
            None => old_time.clone(),
            Some(Value::Null) => None,
            Some(value) => time_text(Some(value)),
        }
    };
    let side = |date: Option<String>, time: Option<String>| match (date, time) {
        (Some(date), Some(time)) => Some(format!("{date} {time}")),
        (Some(date), None) => Some(date),
        (None, Some(time)) => Some(time),
        (None, None) => None,
    };
    FieldLine::Values(side(old_date, old_time), side(new_date, new_time))
}

/// The Recurrence line: the repeat in the words of the item page
/// ([`crate::pages::item::repeat_text`]), never JSON — a value that does not
/// parse reads as no line at all, so no JSON stands in a line either.
fn repeat_line(new: Option<&Value>, old: Option<&Value>) -> FieldLine {
    let parse = |value: Option<&Value>| match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value::<Repeat>(value.clone()).map(Some),
    };
    match (parse(old), parse(new)) {
        (Ok(old), Ok(new)) => FieldLine::Values(
            old.map(|repeat| fmt::cut(&crate::pages::item::repeat_text(&repeat), FIELD_CHARS)),
            new.map(|repeat| fmt::cut(&crate::pages::item::repeat_text(&repeat), FIELD_CHARS)),
        ),
        _ => FieldLine::Skip,
    }
}

/// The project or person line: the items' titles when every id the
/// line names was read and the session shows it; [`FieldLine::Skip`] when one
/// cannot be read — the title is the only text the line holds.
fn ref_line(
    new: Option<&Value>,
    before: Option<&Value>,
    key: &str,
    ctx: &RowContext<'_>,
) -> FieldLine {
    let old = match before.and_then(|before| before.get(key)) {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_str().and_then(|text| ItemId::from_str(text).ok()) {
            Some(id) => match shown_title(id, ctx) {
                Some(title) => Some(title),
                None => return FieldLine::Skip,
            },
            None => return FieldLine::Skip,
        },
    };
    let new = match new {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => match map
            .get("existing")
            .and_then(Value::as_str)
            .and_then(|text| ItemId::from_str(text).ok())
        {
            Some(id) => match shown_title(id, ctx) {
                Some(title) => Some(title),
                None => return FieldLine::Skip,
            },
            None => return FieldLine::Skip, // a `New` ref or a broken one: no title to read
        },
        Some(_) => return FieldLine::Skip,
    };
    FieldLine::Values(old, new)
}

/// The item's title when the batched read returned it and the session shows
/// its level — cut to [`FIELD_CHARS`] like every other line's text.
fn shown_title(id: ItemId, ctx: &RowContext<'_>) -> Option<String> {
    match ctx.by_id.get(&id).copied() {
        Some(item) if sens::shown(ctx.current, item.sensitivity) => {
            Some(fmt::cut(&item.title, FIELD_CHARS))
        }
        _ => None,
    }
}

/// A word value as its plain label: [`kind_word`] or [`status_word`] reads the
/// stored word through its enum's own parser; a word no variant holds reads as
/// `None` — the stored word never stands.
fn label_of(value: Option<&Value>, word: fn(&str) -> Option<String>) -> Option<String> {
    value.and_then(Value::as_str).and_then(word)
}

/// The kind word as its label.
fn kind_word(word: &str) -> Option<String> {
    ItemKind::parse(word)
        .ok()
        .map(|kind| labels::item_kind(kind).to_string())
}

/// The status word as its label.
fn status_word(word: &str) -> Option<String> {
    ItemStatus::parse(word)
        .ok()
        .map(|status| labels::item_status(status).to_string())
}

/// A time value as `HH:MM` — the stored `HH:MM:SS` cut to the hour and minute
/// the item page shows.
fn time_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(value_text)
        .map(|text| text.chars().take(5).collect())
}

/// The patch's value at `key` as the line's text.
fn new_text(patch: &Value, key: &str) -> Option<String> {
    patch.get(key).and_then(value_text)
}

/// The before image's value at `key` as the line's text.
fn old_text(before: Option<&Value>, key: &str) -> Option<String> {
    before
        .and_then(|before| before.get(key))
        .and_then(value_text)
}

/// A JSON value as the line's text: strings bare and cut, numbers and booleans
/// bare, arrays joined with ", ", objects compact — every one cut to
/// [`FIELD_CHARS`]; null and empty read as `None`.
fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) if text.is_empty() => None,
        Value::String(text) => Some(fmt::cut(text, FIELD_CHARS)),
        Value::Array(items) => {
            let texts: Vec<String> = items.iter().filter_map(value_text).collect();
            if texts.is_empty() {
                None
            } else {
                Some(fmt::cut(&texts.join(", "), FIELD_CHARS))
            }
        }
        other => Some(fmt::cut(&other.to_string(), FIELD_CHARS)),
    }
}
