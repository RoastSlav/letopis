//! The edit form's typed shape: the posted form, the display
//! values the form renders and the parsed typed values. Sensitivity is not a
//! field here — its own part and route live in [`sensitivity`] — so a
//! `sensitivity` field in a posted edit form is simply not deserialized and
//! ignored. The markup lives in [`view`].

use jiff::civil::{Date, Time};
use letopis_core::item::{Item, ItemKind, ItemStatus, MAX_TITLE_CHARS, Topic};
use letopis_engine::item_edit::{MAX_BODY_CHARS, parse_topics};
use serde::Deserialize;

mod view;

pub use view::{FormRender, form_view, preview_view};

/// The status error's settled wording: a status the
/// parser does not know and a status the kind does not carry stand alike —
/// the parser's own words never reach the page.
const STATUS_NOT_FIT: &str = "This status does not fit this kind of item.";

/// The form the editor posts. Every field is optional text, so a missing field
/// is an empty one, never a form rejection; `base` and `csrf` are hidden
/// fields the page renders.
#[derive(Deserialize)]
pub struct EditForm {
    /// New title.
    pub title: Option<String>,
    /// New body.
    pub body: Option<String>,
    /// New status, an `ItemStatus::as_str` value.
    pub status: Option<String>,
    /// Anchor date, a `type=date` value.
    pub due: Option<String>,
    /// Anchor time of day, a `type=time` value.
    pub due_time: Option<String>,
    /// Condition text.
    pub waiting_on: Option<String>,
    /// Link text.
    pub url: Option<String>,
    /// Price text.
    pub price: Option<String>,
    /// Comma-separated topics.
    pub topics: Option<String>,
    /// The item's `updated_at` the editor opened with, RFC 3339.
    pub base: Option<String>,
    /// Which button was pressed: `preview` or `save`.
    pub r#do: Option<String>,
    /// The conflict marker: `1` when the form came from
    /// a 409 — a preview or a parse refusal then keeps the comparison, the
    /// "Save mine anyway" button and the stored `base`.
    pub conflict: Option<String>,
    /// The session's CSRF token.
    pub csrf: Option<String>,
}

/// The form's display values: every field as its text. Built from the stored
/// item (the GET) or from the posted form (every re-render keeps what was
/// typed).
pub struct Fields {
    /// Title text.
    pub title: String,
    /// Body text.
    pub body: String,
    /// Status value text.
    pub status: String,
    /// Due date text.
    pub due: String,
    /// Due time text.
    pub due_time: String,
    /// Waiting-on text.
    pub waiting_on: String,
    /// Url text.
    pub url: String,
    /// Price text.
    pub price: String,
    /// Topics text, the current ones joined by `, `.
    pub topics: String,
}

impl Fields {
    /// The item's current values.
    pub fn from_item(item: &Item) -> Self {
        Self {
            title: item.title.clone(),
            body: item.body.clone(),
            status: item.status.as_str().to_string(),
            due: item.due.map(|date| date.to_string()).unwrap_or_default(),
            due_time: item
                .due_time
                .map(|time| time.to_string())
                .unwrap_or_default(),
            waiting_on: item.waiting_on.clone().unwrap_or_default(),
            url: item.url.clone().unwrap_or_default(),
            price: item.price.clone().unwrap_or_default(),
            topics: item
                .topics
                .iter()
                .map(|topic| topic.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// The posted form's values; a missing field is the empty text.
    pub fn from_form(form: &EditForm) -> Self {
        Self {
            title: form.title.clone().unwrap_or_default(),
            body: form.body.clone().unwrap_or_default(),
            status: form.status.clone().unwrap_or_default(),
            due: form.due.clone().unwrap_or_default(),
            due_time: form.due_time.clone().unwrap_or_default(),
            waiting_on: form.waiting_on.clone().unwrap_or_default(),
            url: form.url.clone().unwrap_or_default(),
            price: form.price.clone().unwrap_or_default(),
            topics: form.topics.clone().unwrap_or_default(),
        }
    }
}

/// The parsed typed values of a valid form: the status the kind allows, the
/// two anchor values and the topics.
pub struct Parsed {
    /// The parsed status.
    pub status: ItemStatus,
    /// The parsed due date.
    pub due: Option<Date>,
    /// The parsed due time.
    pub due_time: Option<Time>,
    /// The parsed topics.
    pub topics: Vec<Topic>,
}

/// One form field a parse error stands on: the error's message stands
/// under this field. The three fields the "More" part holds — Waiting on, Link,
/// Price — carry no parse rule, so they are not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The title.
    Title,
    /// The body.
    Body,
    /// The status.
    Status,
    /// The due date.
    Due,
    /// The due time.
    DueTime,
    /// The topics.
    Topics,
}

impl Field {
    /// The field's input id — the anchor the summary's link rides to, and the
    /// error message's id hangs off it.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Title => "edit-title",
            Self::Body => "edit-body",
            Self::Status => "edit-status",
            Self::Due => "edit-due",
            Self::DueTime => "edit-due-time",
            Self::Topics => "edit-topics",
        }
    }
}

/// One error, on one field: the message stands under its field, named by the
/// field's `aria-describedby`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// The field the message stands under.
    pub field: Field,
    /// The message, plain words.
    pub text: String,
}

impl FieldError {
    /// The error on `field` with `text` as its message.
    #[must_use]
    pub fn new(field: Field, text: impl Into<String>) -> Self {
        Self {
            field,
            text: text.into(),
        }
    }

    /// The id of the message line under the field.
    #[must_use]
    pub fn message_id(&self) -> String {
        format!("{}-error", self.field.id())
    }
}

/// Parses the typed fields: the title and the body against their caps, the
/// status against the kind's own list minus `removed` (the editor never
/// removes an item), the two anchor values as `jiff` civil values — a time
/// without a date stands on its field — and the topics through
/// [`parse_topics`](letopis_engine::item_edit::parse_topics). The bad-date,
/// bad-time and bad-status messages are the settled sentences above — the
/// parsers' own words appear nowhere. The body cap counts what the engine
/// counts: the posted text with CRLF and lone CR normalised to LF — browsers
/// post CRLF — and only when the body differs from the stored one, so an old
/// over-long body never blocks a title edit. Every failure is one
/// [`FieldError`] on its field; a non-empty list means 422. Any other
/// `Invalid` from the engine is not a field's: it shows as the one message
/// above the form.
///
/// `stored_body` is the stored item's body, the comparison the engine makes
/// before it counts.
pub fn parse_fields(
    fields: &Fields,
    kind: ItemKind,
    stored_body: &str,
) -> Result<Parsed, Vec<FieldError>> {
    let mut errors: Vec<FieldError> = Vec::new();
    let title = fields.title.trim();
    if title.is_empty() {
        errors.push(FieldError::new(Field::Title, "The title is empty."));
    } else if title.chars().count() > MAX_TITLE_CHARS {
        errors.push(FieldError::new(
            Field::Title,
            format!("The title is longer than {MAX_TITLE_CHARS} characters."),
        ));
    }
    let body = fields.body.replace("\r\n", "\n").replace('\r', "\n");
    if body != stored_body && body.chars().count() > MAX_BODY_CHARS {
        errors.push(FieldError::new(
            Field::Body,
            format!("The body is longer than {MAX_BODY_CHARS} characters."),
        ));
    }
    let status = match ItemStatus::parse(&fields.status) {
        Err(_) => {
            errors.push(FieldError::new(Field::Status, STATUS_NOT_FIT));
            None
        }
        Ok(status) if status != ItemStatus::Removed && kind.statuses().contains(&status) => {
            Some(status)
        }
        Ok(_) => {
            errors.push(FieldError::new(Field::Status, STATUS_NOT_FIT));
            None
        }
    };
    let due = match parse_optional(&fields.due) {
        Ok(value) => value,
        Err(()) => {
            errors.push(FieldError::new(
                Field::Due,
                "This is not a date. Use the picker or YYYY-MM-DD.",
            ));
            None
        }
    };
    let due_time = match parse_optional(&fields.due_time) {
        Ok(Some(_)) if fields.due.trim().is_empty() => {
            errors.push(FieldError::new(Field::DueTime, "The time needs a date."));
            None
        }
        Ok(value) => value,
        Err(()) => {
            errors.push(FieldError::new(
                Field::DueTime,
                "This is not a time. Use HH:MM.",
            ));
            None
        }
    };
    let topics = match parse_topics(&fields.topics) {
        Ok(topics) => topics,
        Err(error) => {
            errors.push(FieldError::new(Field::Topics, error.to_string()));
            Vec::new()
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let Some(status) = status else {
        // Unreachable: a missing status always pushed an error above.
        return Err(errors);
    };
    Ok(Parsed {
        status,
        due,
        due_time,
        topics,
    })
}

/// An optional typed value: empty text is `None`, bad text is the error —
/// the settled wording stands at the call, never the parser's own words. The conflict comparison parses its fields on their
/// own the same way, hence `pub(super)`.
pub(super) fn parse_optional<T: std::str::FromStr>(raw: &str) -> Result<Option<T>, ()> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    raw.parse::<T>().map(Some).map_err(|_| ())
}
