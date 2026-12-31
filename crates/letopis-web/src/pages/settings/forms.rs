//! The per-key controls: one small edit form
//! per editable entry — hidden `path`, `kind` and `csrf`, the control its value
//! type asks for, and one "Save" button in the same row as the input. The
//! control follows [`KeyView::ty`]: `Bool` a `<select>` labelled On / Off
//! (values unchanged), `Number` a text input with `inputmode="decimal"`, `Text`
//! a text input, `List` a `<textarea>` holding the TOML array text; a hidden
//! key renders an EMPTY input with `placeholder="<literal hidden>"`, never its
//! value, so saving an untouched form posts no literal. The add-key
//! form stands in a closed "Add a key" details whose summary carries a real
//! heading, like the edit form's "More".

use letopis_core::admin::{KeyView, ValueKind, ValueType};
use maud::{Markup, html};

use crate::icons;

/// The fixed text a hidden secret literal shows in place of its value, and the
/// placeholder of its empty input.
pub const HIDDEN_LITERAL: &str = "<literal hidden>";

/// The hidden `kind` field's value for a value type: what `POST /settings/set`
/// reads the typed text as.
#[must_use]
pub fn kind_of(ty: ValueType) -> &'static str {
    match ty {
        ValueType::Bool => "bool",
        ValueType::Number => "number",
        ValueType::List => "array",
        ValueType::Text | ValueType::Complex => "string",
    }
}

/// One entry's edit form: the hidden fields, the control and the Save button —
/// the control and the button on one row (the stylesheet's
/// `.setting-entry form.setting-form` rule). The control holds the entry's
/// present value once.
pub fn edit_form(key: &KeyView, csrf: &str) -> Markup {
    html! {
        form method="post" action="/settings/set" class="setting-form" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="path" value=(key.path);
            input type="hidden" name="kind" value=(kind_of(key.ty));
            (control(key))
            button type="submit" class="btn btn-secondary" { "Save" }
        }
    }
}

/// The add-key form below the entries: the "Add a key" details — the
/// summary's heading like the edit form's "More" — open when the section is
/// empty or when it comes back with an error. The key field is
/// `required` with the server's own pattern; the value is read like the command
/// line reads it: TOML when it is TOML, a string otherwise — the hint under the
/// row says so.
///
/// `error` is the refusal's `(message, kept key)`: the message stands at the
/// key field in the edit form's look and structure — the line outside the
/// label, `aria-describedby`, `aria-invalid`, the autofocus — and the key stays
/// in the field. The value field is always empty: the web cannot know whether a
/// new key is a secret one, so no typed value ever comes back.
pub fn add_form(section: &str, csrf: &str, empty: bool, error: Option<(&str, &str)>) -> Markup {
    let open = empty || error.is_some();
    let inner = html! {
        summary {
            h2 { "Add a key" }
        }
        form method="post" action="/settings/set" class="setting-add-form" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="kind" value="new";
            input type="hidden" name="section" value=(section);
            div class="setting-add-row" {
                (key_field(error))
                div class="edit-field" {
                    label {
                        "Value"
                        input type="text" id="add-value" name="value"
                            placeholder="true, 30, [1, 2] or text";
                    }
                }
                button type="submit" class="btn btn-secondary" { "Add key" }
            }
            p class="hint" {
                "Text that is TOML (3, true, [1,2]) is taken as such; anything else is text. Quote it to force text."
            }
        }
    };
    if open {
        html! {
            details class="system" open { (inner) }
        }
    } else {
        html! {
            details class="system" { (inner) }
        }
    }
}

/// The key field: the plain input, or — when the form came back
/// with a refusal — the error states and the kept key: `aria-invalid`, the
/// message's `aria-describedby`, the autofocus, and the message line outside
/// the label under it, like the edit form's fields.
fn key_field(error: Option<(&str, &str)>) -> Markup {
    match error {
        Some((message, key)) => html! {
            div class="edit-field" {
                label {
                    "Key"
                    // The hyphens are escaped: browsers compile `pattern` with
                    // the `v` flag and silently ignore a wrong one.
                    input type="text" id="add-key" name="key" placeholder="codex.model"
                        pattern="[A-Za-z0-9_\\-]+(\\.[A-Za-z0-9_\\-]+)*" required value=(key)
                        aria-invalid="true" aria-describedby="add-key-error" autofocus;
                }
                p class="is-bad" id="add-key-error" {
                    (icons::alert_circle())
                    " "
                    (message)
                }
            }
        },
        None => html! {
            div class="edit-field" {
                label {
                    "Key"
                    // Required, so the browser refuses an empty key before it
                    // is sent, and the pattern mirrors the server's rule:
                    // letters, digits, `_` and `-`, joined by dots.
                    input type="text" id="add-key" name="key" placeholder="codex.model"
                        pattern="[A-Za-z0-9_\\-]+(\\.[A-Za-z0-9_\\-]+)*" required;
                }
            }
        },
    }
}

/// The control for a key: a hidden secret gets an empty input with the
/// placeholder, a bool a `<select>` with its current option selected, a list a
/// `<textarea>` with the TOML array text, a number a text input with
/// `inputmode="decimal"`, everything else a text input carrying the current
/// text (a reference pre-filled with its reference). Every control carries the
/// key's full path as its `aria-label` (b): the inputs and the
/// select have no visible label of their own.
fn control(key: &KeyView) -> Markup {
    if key.kind == ValueKind::Hidden {
        return html! {
            input type="text" name="value" aria-label=(key.path) placeholder=(HIDDEN_LITERAL) {}
        };
    }
    match key.ty {
        ValueType::Bool => bool_select(&key.value, &key.path),
        ValueType::Number => html! {
            input type="text" name="value" aria-label=(key.path) inputmode="decimal"
                value=(key.value) {}
        },
        ValueType::List => html! {
            textarea name="value" aria-label=(key.path) rows="2" { (key.value) }
        },
        _ => html! {
            input type="text" name="value" aria-label=(key.path) value=(key.value) {}
        },
    }
}

/// The bool `<select>`: the two options labelled On / Off, the
/// current one carrying `selected`, the values unchanged (`true`/`false`). maud
/// has no conditional attribute, so the two options are written twice; the
/// `aria-label` is the key's full path, escaped by maud like every value.
fn bool_select(value: &str, label: &str) -> Markup {
    html! {
        select name="value" aria-label=(label) {
            @if value == "true" {
                option value="true" selected="selected" { "On" }
            } @else {
                option value="true" { "On" }
            }
            @if value == "false" {
                option value="false" selected="selected" { "Off" }
            } @else {
                option value="false" { "Off" }
            }
        }
    }
}
