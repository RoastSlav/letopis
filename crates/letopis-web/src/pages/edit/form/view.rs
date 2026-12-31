//! The edit form's markup: the form itself — the fields in the settled
//! order (Title, Body, the Status / Due / Due time row, Topics, then the
//! closed "More" part with Waiting on, Link and Price), the widths, the
//! leave-guard mark and the two buttons with Save first, so Enter in a field
//! saves — and the preview below it. The typed shape lives in [`super`].

use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus};
use maud::{Markup, html};

use crate::icons;
use crate::labels;
use crate::message::{Kind, Message};
use crate::pages::edit::form::{Field, FieldError, Fields};

/// What one form render stands for: the item's id and kind, the values to
/// show, the `base`, the note, the field errors, the leave-guard mark and the
/// preview below the form.
pub struct FormRender<'a> {
    /// The item being edited.
    pub id: ItemId,
    /// Its kind, for the status select.
    pub kind: ItemKind,
    /// The values the fields hold.
    pub fields: &'a Fields,
    /// The hidden `base` value.
    pub base: &'a str,
    /// The note line above the form, if any.
    pub note: Option<&'a str>,
    /// The errors that stand at their fields: each message under its
    /// field, the one message above counting them.
    pub field_errors: &'a [FieldError],
    /// The leave guard's mark: `"clean"` — the form holds the stored
    /// values, and the script asks only when a field differs from its first
    /// value — or `"dirty"`, when the render holds text that is not saved yet
    /// (a preview, a 422, a 409), and the script always asks.
    pub guard: &'static str,
    /// The Save button's words: "Save" everywhere, and "Save
    /// mine anyway" on the conflict page, where saving overwrites knowingly.
    pub save_label: &'static str,
    /// The conflict marker: `true` on the 409 page and
    /// on every reply a posted form with the marker answers — the form then
    /// carries the hidden `conflict=1` again, so the marker rides the next
    /// preview or refusal.
    pub conflict: bool,
    /// The Markdown preview below the form, if any.
    pub preview: Option<Markup>,
}

/// The form markup: the note and the error summary above it, the fields in the
/// settled order with their errors at the field, the hidden `base` and `csrf`
/// and the two buttons with Save first. The textarea's leading extra newline is
/// what makes a body starting with one survive a round trip. The preview and
/// the sensitivity part sit below, built by [`preview_view`](self::preview_view)
/// and [`form_view`](crate::pages::edit::sensitivity::form_view).
#[must_use]
pub fn form_view(render: &FormRender<'_>, csrf: &str) -> Markup {
    let FormRender {
        id,
        kind,
        fields,
        base,
        note,
        field_errors,
        guard,
        save_label,
        conflict,
        preview: _,
    } = render;
    html! {
        @if let Some(note) = note {
            (Message::new(Kind::Ok, html! { (note) }).render())
        }
        @if let Some(summary) = error_summary(field_errors) {
            (summary)
        }
        form method="post" action=(format!("/items/{id}/edit")) data-guard=(guard) {
            (input_field("Title", "title", "text", &fields.title, Field::Title, field_errors, None))
            (body_field(&fields.body, Field::Body, field_errors))
            div class="edit-row" {
                (status_field(*kind, &fields.status, Field::Status, field_errors))
                (input_field("Due", "due", "date", &fields.due, Field::Due, field_errors, None))
                (input_field("Due time", "due_time", "time", &fields.due_time, Field::DueTime, field_errors, None))
            }
            (input_field("Topics", "topics", "text", &fields.topics, Field::Topics, field_errors, Some("Separate topics with commas.")))
            (more_view(fields))
            input type="hidden" name="base" value=(base);
            @if *conflict {
                input type="hidden" name="conflict" value="1";
            }
            input type="hidden" name="csrf" value=(csrf);
            div class="edit-actions" {
                button type="submit" name="do" value="save" class="btn btn-primary" { (save_label) }
                button type="submit" name="do" value="preview" class="btn btn-secondary" { "Preview" }
            }
        }
    }
}

/// The one message above the form when fields need a look: the count
/// of them, the sentence linking to the first wrong field.
#[must_use]
fn error_summary(errors: &[FieldError]) -> Option<Markup> {
    let first = errors.first()?;
    let text = match errors.len() {
        1 => "1 field needs a look.".to_string(),
        count => format!("{count} fields need a look."),
    };
    Some(
        Message::new(
            Kind::Error,
            html! {
                a href=(format!("#{}", first.field.id())) { (text) }
            },
        )
        .render(),
    )
}

/// The error standing on `field`, if any.
fn error_for(errors: &[FieldError], field: Field) -> Option<&FieldError> {
    errors.iter().find(|error| error.field == field)
}

/// Whether `field` is the first wrong one: it takes the autofocus.
fn is_first(errors: &[FieldError], field: Field) -> bool {
    errors.first().is_some_and(|first| first.field == field)
}

/// The error line under its field: the alert icon beside the words, in the bad
/// colour. No space is reserved for it — it stands only with a reply, so the
/// page never jumps while typing.
#[must_use]
fn error_line(error: &FieldError) -> Markup {
    html! {
        p class="is-bad" id=(error.message_id()) {
            (icons::alert_circle())
            " "
            (error.text)
        }
    }
}

/// One labelled input: the label text, the input with its id and — when the
/// field has an error — `aria-invalid`, the message's `aria-describedby` and,
/// for the first wrong field, the autofocus. maud has no conditional
/// attribute, so the states stand as whole elements.
#[must_use]
fn input_field(
    label: &str,
    name: &str,
    input_type: &str,
    value: &str,
    field: Field,
    errors: &[FieldError],
    hint: Option<&str>,
) -> Markup {
    let error = error_for(errors, field);
    let control = match error {
        Some(error) if is_first(errors, field) => html! {
            input type=(input_type) name=(name) id=(field.id()) value=(value)
                aria-invalid="true"
                aria-describedby=(error.message_id())
                autofocus;
        },
        Some(error) => html! {
            input type=(input_type) name=(name) id=(field.id()) value=(value)
                aria-invalid="true"
                aria-describedby=(error.message_id());
        },
        None => html! {
            input type=(input_type) name=(name) id=(field.id()) value=(value);
        },
    };
    field_box(label, control, hint, error)
}

/// The field's box: the label with its control and
/// hint, then the error line **outside** the label under it — the label's
/// name is not the error — at most as wide as the field. The box carries the
/// gap between fields.
fn field_box(
    name: &str,
    control: Markup,
    hint: Option<&str>,
    error: Option<&FieldError>,
) -> Markup {
    html! {
        div class="edit-field" {
            label {
                (name)
                (control)
                @if let Some(hint) = hint {
                    small class="hint" { (hint) }
                }
            }
            @if let Some(error) = error {
                (error_line(error))
            }
        }
    }
}

/// The Body field: the textarea with rows="6" for browsers without
/// `field-sizing`, the same error states and the leading extra newline.
#[must_use]
fn body_field(value: &str, field: Field, errors: &[FieldError]) -> Markup {
    let error = error_for(errors, field);
    let control = match error {
        Some(error) if is_first(errors, field) => html! {
            textarea name="body" id="edit-body" rows="6"
                aria-invalid="true"
                aria-describedby=(error.message_id())
                autofocus { "\n" (value) }
        },
        Some(error) => html! {
            textarea name="body" id="edit-body" rows="6"
                aria-invalid="true"
                aria-describedby=(error.message_id()) { "\n" (value) }
        },
        None => html! {
            textarea name="body" id="edit-body" rows="6" { "\n" (value) }
        },
    };
    field_box("Body", control, None, error)
}

/// The Status select: the kind's statuses minus `removed`, the current one
/// selected, the same error states. The options read as labels — "Open",
/// "Done" — while `value=` stays the raw name the form
/// posts.
#[must_use]
fn status_field(kind: ItemKind, value: &str, field: Field, errors: &[FieldError]) -> Markup {
    let options = html! {
        @for status in kind.statuses() {
            @if *status != ItemStatus::Removed {
                @if status.as_str() == value {
                    option value=(status.as_str()) selected { (labels::item_status(*status)) }
                } @else {
                    option value=(status.as_str()) { (labels::item_status(*status)) }
                }
            }
        }
    };
    let error = error_for(errors, field);
    let control = match error {
        Some(error) if is_first(errors, field) => html! {
            select name="status" id="edit-status"
                aria-invalid="true"
                aria-describedby=(error.message_id())
                autofocus { (options) }
        },
        Some(error) => html! {
            select name="status" id="edit-status"
                aria-invalid="true"
                aria-describedby=(error.message_id()) { (options) }
        },
        None => html! {
            select name="status" id="edit-status" { (options) }
        },
    };
    field_box("Status", control, None, error)
}

/// The closed "More" part: Waiting on, Link and Price — the fields the
/// form shows last — standing like the item page's closed parts. Its summary
/// stands first in the part and reads
/// "More: waiting on, link, price"; without a summary the browser shows its
/// fallback word "Details". It opens when one of them holds a value.
#[must_use]
fn more_view(fields: &Fields) -> Markup {
    let inner = html! {
        summary {
            h2 { "More: waiting on, link, price" }
        }
        label {
            "Waiting on"
            input type="text" name="waiting_on" value=(fields.waiting_on);
        }
        label {
            "Link"
            input type="text" name="url" inputmode="url" value=(fields.url);
        }
        label {
            "Price"
            input type="text" name="price" value=(fields.price);
        }
    };
    let open = !fields.waiting_on.trim().is_empty()
        || !fields.url.trim().is_empty()
        || !fields.price.trim().is_empty();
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

/// The labelled `section.preview` below the form with the rendered Markdown,
/// or nothing when the render holds no preview.
#[must_use]
pub fn preview_view(preview: &Option<Markup>) -> Markup {
    match preview {
        Some(preview) => html! {
            section class="preview" {
                h2 { "Preview" }
                div class="md" { (preview) }
            }
        },
        None => Markup::default(),
    }
}
