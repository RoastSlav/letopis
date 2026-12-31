//! One field of a collector card: whether it is open or folded
//! away, its hint line, and its markup. Open are the fields set here and every
//! field with an error, a stored-now note or an ignored stored value; the rest
//! stand in the card's closed "Not set here" part, in the same groups. The hint
//! line stands outside the value wrapper the script hides and ends with the
//! key's path. Every value goes through maud's escaping; the script reads
//! `data-` attributes and sets `hidden`, never builds HTML.

use std::collections::BTreeMap;

use maud::{Markup, html};

use crate::icons;
use crate::pages::collector::form::{self, Field, FieldSpec, Kind, Mode};

use super::Card;
use super::controls::{bool_select, control, mode_select};

/// The card's fields in [`form::FIELDS`] order: the field as the card shows it,
/// the default when the section holds nothing for it.
pub(super) fn field_of(card: &Card, spec: FieldSpec) -> Field {
    card.fields.get(&spec.name()).cloned().unwrap_or_default()
}

/// The stored field of one spec: what the section holds before a refusal's
/// refill.
pub(super) fn stored_of(stored: &BTreeMap<String, Field>, spec: FieldSpec) -> Field {
    stored.get(&spec.name()).cloned().unwrap_or_default()
}

/// Whether the field is set here: a bool with an answer, a list or a number in
/// [`Mode::Set`].
pub(super) fn is_set(spec: FieldSpec, field: &Field) -> bool {
    match spec.kind {
        Kind::Bool => field.yes.is_some(),
        _ => field.mode == Mode::Set,
    }
}

/// Whether the field stands open: set here, or carrying an error, a stored-now
/// note or an ignored stored value — the last two must stay visible with their
/// "Saving removes it" line — or a change that
/// waits: stored here but posted as the computer's own file in a refused save.
pub(super) fn is_open(spec: FieldSpec, field: &Field, stored: &Field, card: &Card) -> bool {
    is_set(spec, field)
        || field.ignored
        || card
            .alert
            .as_ref()
            .is_some_and(|alert| alert.field.as_deref() == Some(spec.path().as_str()))
        || (is_set(spec, stored) && !is_set(spec, field))
}

/// The hint line of one field: its hint, then the key's path as the last words
/// ("folders.max_files in the file") — the raw path left the label.
fn hint_line(spec: FieldSpec) -> String {
    match spec.hint {
        Some(hint) => format!("{hint} {} in the file", spec.path()),
        None => format!("{} in the file", spec.path()),
    }
}

/// One group of a card: its legend and the fields of its member that are open
/// (`true`) or folded (`false`), in [`form::FIELDS`] order.
pub(super) fn fieldset(title: &str, member: &str, card: &Card, open: bool) -> Markup {
    html! {
        fieldset class="collector-set" {
            legend { (title) }
            @for spec in form::FIELDS {
                @if spec.member == member
                    && is_open(
                        *spec,
                        &field_of(card, *spec),
                        &stored_of(&card.stored_fields, *spec),
                        card,
                    ) == open
                {
                    (field_view(*spec, card))
                }
            }
        }
    }
}

/// One field: the label, the choice and the value in one row, the hint line
/// under the row, the warning for an ignored stored value, the "Stored now"
/// line and — after a refusal — the error in the edit form's look. The refusal
/// marks the control that holds the wrong thing: a bad
/// mode marks the mode select, a bad value marks the value; a bool field's one
/// select is both, so any refusal marks it. The marked control carries
/// `aria-invalid`, the hint and the error in `aria-describedby` and the
/// autofocus; the others stay unmarked.
fn field_view(spec: FieldSpec, card: &Card) -> Markup {
    let field = field_of(card, spec);
    let id = format!("collector-{}", spec.name());
    // The visible name labels the selector: the one select of a bool field, the
    // mode select of a list or a number.
    let label_for = if spec.kind == Kind::Bool {
        id.clone()
    } else {
        format!("{id}-mode")
    };
    let message = card
        .alert
        .as_ref()
        .filter(|alert| alert.field.as_deref() == Some(spec.path().as_str()))
        .map(|alert| alert.message.clone());
    let refused = message.is_some();
    let mode_bad = refused && spec.kind != Kind::Bool && field.mode == Mode::Local;
    let value_bad = refused && spec.kind != Kind::Bool && field.mode == Mode::Set;
    let stored_now = card.stored_now.get(&spec.name()).cloned();
    // The value's description: its hint, the ignored note when the stored
    // value is unusable (it names the note again), the error
    // when the value is what is wrong, the "Stored now" line when the section
    // changed.
    let mut value_ids: Vec<String> = vec![format!("{id}-hint")];
    if field.ignored {
        value_ids.push(format!("{id}-ignored"));
    }
    if value_bad {
        value_ids.push(format!("{id}-error"));
    }
    if stored_now.is_some() {
        value_ids.push(format!("{id}-stored"));
    }
    let value_described = Some(value_ids.join(" "));
    // The mode select's description: the hint and the error when the mode is
    // what is wrong, the ignored note when the stored value is unusable.
    let mut mode_ids: Vec<String> = Vec::new();
    if mode_bad {
        mode_ids.push(format!("{id}-hint"));
        mode_ids.push(format!("{id}-error"));
    }
    if field.ignored {
        mode_ids.push(format!("{id}-ignored"));
    }
    let mode_described = (!mode_ids.is_empty()).then(|| mode_ids.join(" "));
    // A bool field's one select carries everything: hint, ignored note, error
    // and "Stored now" line.
    let mut bool_ids: Vec<String> = vec![format!("{id}-hint")];
    if field.ignored {
        bool_ids.push(format!("{id}-ignored"));
    }
    if refused {
        bool_ids.push(format!("{id}-error"));
    }
    if stored_now.is_some() {
        bool_ids.push(format!("{id}-stored"));
    }
    let bool_described = bool_ids.join(" ");
    html! {
        div class="collector-field" data-field="" {
            label for=(label_for) { (spec.label) }
            div class="collector-row" {
                @if spec.kind == Kind::Bool {
                    (bool_select(spec, &id, &field, Some(bool_described), refused))
                } @else {
                    (mode_select(spec, &id, &field, mode_described, mode_bad))
                    div class="collector-value" data-value="" {
                        (control(spec, &id, &field, value_described, value_bad))
                    }
                }
            }
            p class="hint" id=(format!("{id}-hint")) { (hint_line(spec)) }
            @if field.ignored {
                // The warning about an unusable stored value, under its own
                // field, linked by `aria-describedby`.
                p class="hint" id=(format!("{id}-ignored")) {
                    "The stored value is not valid and is ignored. Saving removes it."
                }
            }
            @if let Some(words) = &stored_now {
                // What the store holds now, beside the field, escaped by maud
                // like every value.
                p class="hint" id=(format!("{id}-stored")) { "Stored now: " (words) }
            }
            @if let Some(text) = message {
                // The error in the edit form's look: the icon beside the words,
                // outside the label, linked by `aria-describedby`.
                p class="is-bad" id=(format!("{id}-error")) {
                    (icons::alert_circle())
                    " "
                    (text)
                }
            }
        }
    }
}
