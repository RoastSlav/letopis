//! The collector page's field controls (follow-up, R7): the selectors and the value control of one
//! field — the bool select with its three answers, the mode select with its two,
//! and the list's text area or the number's box. The marked control (the one
//! that holds the wrong thing after a refusal) carries `aria-invalid`, the hint
//! and the error in `aria-describedby` and the autofocus; the maud toggles keep
//! one copy of the markup. Every value goes through maud's escaping; the script
//! reads `data-` attributes and sets `hidden`, never builds HTML.

use maud::{Markup, html};

use crate::pages::collector::form::{self, Field, FieldSpec, Kind, Mode};

/// The one select of a bool field: the computer's own file, Yes and No, the
/// stored or posted answer carrying `selected`; `marked` adds the error states
/// and the autofocus.
pub(super) fn bool_select(
    spec: FieldSpec,
    id: &str,
    field: &Field,
    described: Option<String>,
    marked: bool,
) -> Markup {
    let label = format!("{}: yes, no or the computer's own file", spec.label);
    html! {
        select name=(spec.name()) id=(id) aria-label=(label)
            aria-describedby=[described] aria-invalid=[marked.then_some("true")] autofocus[marked] {
            (bool_options(field))
        }
    }
}

/// The three answers of a bool field's select, the chosen one carrying
/// `selected`.
fn bool_options(field: &Field) -> Markup {
    html! {
        (answer_option("local", field.yes.is_none(), "Use the computer's own file"))
        (answer_option("yes", field.yes == Some(true), "Yes"))
        (answer_option("no", field.yes == Some(false), "No"))
    }
}

/// One of the three answers of a bool field's select.
fn answer_option(value: &str, chosen: bool, words: &str) -> Markup {
    html! {
        @if chosen {
            option value=(value) selected="selected" { (words) }
        } @else {
            option value=(value) { (words) }
        }
    }
}

/// One mode option: the mode's words, the card's mode carrying `selected`.
fn mode_option(mode: Mode, chosen: Mode) -> Markup {
    html! {
        @if mode == chosen {
            option value=(mode.as_str()) selected="selected" { (mode.label()) }
        } @else {
            option value=(mode.as_str()) { (mode.label()) }
        }
    }
}

/// The mode selector of a list or a number field; `marked` (a bad mode) adds
/// the error states and the autofocus, and the described list carries the hint
/// and the error beside the ignored note.
pub(super) fn mode_select(
    spec: FieldSpec,
    id: &str,
    field: &Field,
    described: Option<String>,
    marked: bool,
) -> Markup {
    let label = format!("{}: how it is set", spec.label);
    let mode_id = format!("{id}-mode");
    html! {
        select name=(spec.mode_name()) id=(mode_id) aria-label=(label)
            aria-describedby=[described] aria-invalid=[marked.then_some("true")] autofocus[marked] {
            (mode_options(field))
        }
    }
}

/// The two modes of a list or a number field's selector.
fn mode_options(field: &Field) -> Markup {
    html! {
        (mode_option(Mode::Local, field.mode))
        (mode_option(Mode::Set, field.mode))
    }
}

/// The value control of a list or a number field: its own accessible name (
/// the visible label names the selector), `data-value` for the
/// script, and — `marked` (a bad value) — the error states and the autofocus.
pub(super) fn control(
    spec: FieldSpec,
    id: &str,
    field: &Field,
    described: Option<String>,
    marked: bool,
) -> Markup {
    let name = spec.name();
    let label = match spec.kind {
        Kind::List => format!("{}: one per line", spec.label),
        Kind::Number => format!(
            "{}: a whole number from 1 to {}",
            spec.label,
            form::MAX_FILES
        ),
        Kind::Bool => spec.label.to_string(),
    };
    match spec.kind {
        Kind::List => html! {
            textarea name=(name) id=(id) data-value="" rows="4" aria-label=(label)
                aria-invalid=[marked.then_some("true")] autofocus[marked]
                aria-describedby=[described] {
                (field.text)
            }
        },
        Kind::Number => html! {
            input type="number" name=(name) id=(id) data-value="" min="1"
                max=(form::MAX_FILES) value=(field.text) aria-label=(label)
                aria-invalid=[marked.then_some("true")] autofocus[marked]
                aria-describedby=[described];
        },
        // A bool field is its own select ([`bool_select`]); it has no value beside it.
        Kind::Bool => Markup::default(),
    }
}
