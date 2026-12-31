//! The edit page's other views: the conflict page
//! (409) with both values per changed field, the sensitivity refusal (403) and
//! the removed-item 404. The handlers check sensitivity before any of them
//! renders, so the conflict page only ever shows stored text to a session that
//! may see the item.

use std::borrow::Cow;

use jiff::civil::{Date, Time};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus};
use letopis_engine::item_edit::parse_topics;
use maud::{Markup, html};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{self, Col, Role};
use crate::message::{Kind, Message};
use crate::pages::edit::form::{
    FieldError, Fields, FormRender, Parsed, form_view, parse_optional, preview_view,
};

/// The 409 conflict page: the heading, the
/// comparison — one row per changed field with both values, "Yours" and
/// "Stored now", through the one list component, stacked on a phone — or, when
/// nothing in the form differs from what is stored, the one sentence that says
/// what changed instead; then the form with the **submitted** values, the
/// stored item's current `updated_at` as its `base` and the hidden
/// `conflict=1` marker. The Save button says "Save mine
/// anyway": saving again is a conscious overwrite. Nothing was written.
pub fn conflict_page(
    ctx: &Ctx,
    id: ItemId,
    kind: ItemKind,
    fields: &Fields,
    parsed: &Parsed,
    stored: &Item,
) -> Response {
    let csrf = ctx.session.as_ref().map(|s| s.csrf.as_str()).unwrap_or("");
    let base = stored.updated_at.to_string();
    let render = FormRender {
        id,
        kind,
        fields,
        base: &base,
        note: None,
        field_errors: &[],
        guard: "dirty",
        save_label: "Save mine anyway",
        conflict: true,
        preview: None,
    };
    let body = html! {
        h1 { "Edit item" }
        (comparison(fields, Some(parsed), stored))
        (form_view(&render, csrf))
    };
    (
        StatusCode::CONFLICT,
        layout::page(ctx, "Edit item", Some(Nav::Items), body),
    )
        .into_response()
}

/// What a posted form carrying the conflict marker asked for:
/// a preview renders the body below the form and moves the form's
/// `base` to the stored `updated_at` — it shows the full comparison; a
/// refusal keeps the **posted** `base`, so anything newer than what was shown
/// conflicts again and the user never overwrites a change unseen.
pub enum ConflictAction<'a> {
    /// A preview: the body's rendered `preview` stands below the form.
    Preview {
        /// The body's rendered Markdown.
        preview: Markup,
    },
    /// A refusal: the parse's `field_errors` stand at their fields (none for
    /// the engine's), `notice` is the engine's one message above the form and
    /// `base` the base the form posted.
    Refused {
        /// The parse's errors, at their fields.
        field_errors: &'a [FieldError],
        /// The engine's message above the form, when the refusal is the
        /// engine's.
        notice: Option<&'a str>,
        /// The posted `base` — the form keeps it.
        base: &'a str,
    },
}

/// The reply a posted form carrying the conflict marker answers with: the comparison against the item as loaded
/// now — the table with both values per changed field, or the one sentence
/// when nothing differs — then the form with the **submitted** values, "Save
/// mine anyway" and the marker again. A preview moves the form's `base` to
/// the stored `updated_at` and renders the body below; a refusal keeps the
/// posted `base` and stands its errors and the engine's message. The status
/// is the action's own (a preview's 200, a refusal's 422). Nothing was
/// written.
pub fn conflict_reply(
    ctx: &Ctx,
    stored: &Item,
    fields: &Fields,
    parsed: Option<&Parsed>,
    action: ConflictAction<'_>,
) -> Response {
    let csrf = ctx.session.as_ref().map(|s| s.csrf.as_str()).unwrap_or("");
    let (base, status) = match action {
        ConflictAction::Preview { .. } => {
            (Cow::Owned(stored.updated_at.to_string()), StatusCode::OK)
        }
        ConflictAction::Refused { base, .. } => {
            (Cow::Borrowed(base), StatusCode::UNPROCESSABLE_ENTITY)
        }
    };
    let (field_errors, notice, preview) = match action {
        ConflictAction::Preview { preview } => {
            let none: &[FieldError] = &[];
            (none, None, Some(preview))
        }
        ConflictAction::Refused {
            field_errors,
            notice,
            ..
        } => (field_errors, notice, None),
    };
    let render = FormRender {
        id: stored.id,
        kind: stored.kind,
        fields,
        base: &base,
        note: None,
        field_errors,
        guard: "dirty",
        save_label: "Save mine anyway",
        conflict: true,
        preview,
    };
    let body = html! {
        h1 { "Edit item" }
        @if let Some(notice) = notice {
            (Message::new(Kind::Error, html! { (notice) }).render())
        }
        (comparison(fields, parsed, stored))
        (form_view(&render, csrf))
        (preview_view(&render.preview))
    };
    (
        status,
        layout::page(ctx, "Edit item", Some(Nav::Items), body),
    )
        .into_response()
}

/// The comparison block: the message, then the table — "Changes since you
/// opened", one row per changed field with both values — or, when nothing in
/// the form differs from what is stored, the one
/// sentence that says what changed instead. `parsed` is `None` when the
/// form's parse failed: the typed fields then parse on their own, the ones that do not parse still compare as text.
fn comparison(fields: &Fields, parsed: Option<&Parsed>, stored: &Item) -> Markup {
    let rows = conflict_rows(fields, parsed, stored);
    if rows.is_empty() {
        return html! {
            (Message::new(
                Kind::Error,
                html! { "Something else about this item changed. Your text is the same as what is stored." },
            )
            .render())
        };
    }
    let cols = [
        Col::new("Field", Role::Title),
        Col::new("Yours", Role::Text),
        Col::new("Stored now", Role::Text),
    ];
    let cells: Vec<Vec<Markup>> = rows
        .into_iter()
        .map(|(label, yours, stored_now)| vec![html! { (label) }, yours, stored_now])
        .collect();
    html! {
        (Message::new(
            Kind::Error,
            html! { "This item changed after you opened it. Nothing was written." },
        )
        .render())
        (list::list("Changes since you opened", &cols, cells))
    }
}

/// One row per field whose stored value differs from the submitted one,
/// compared the way the engine compares them (title and optional text
/// trimmed, CRLF normalized): the field's name, the submitted value and the
/// stored value. The rows that need the parse — status, the two anchors,
/// topics — compare the typed values when `parsed` holds them; when the parse
/// failed (b) each of them parses on its own: a field that parses compares its value and stands in typed form, a
/// field that does not still compares its raw text against the stored values
/// written the way the form writes them — [`Fields::from_item`]'s own — so no
/// row is lost and the "same" sentence never stands wrongly. The body is a
/// `<pre>` in both columns; every value is escaped.
fn conflict_rows(
    fields: &Fields,
    parsed: Option<&Parsed>,
    stored: &Item,
) -> Vec<(&'static str, Markup, Markup)> {
    let mut rows: Vec<(&'static str, Markup, Markup)> = Vec::new();
    if fields.title.trim() != stored.title {
        rows.push(("Title", html! { (fields.title) }, html! { (stored.title) }));
    }
    if normalize(&fields.body) != stored.body {
        rows.push((
            "Body",
            html! { pre { (fields.body) } },
            html! { pre { (stored.body) } },
        ));
    }
    let form = Fields::from_item(stored);
    match parsed {
        Some(parsed) => {
            if parsed.status != stored.status {
                rows.push((
                    "Status",
                    html! { (labels::item_status(parsed.status)) },
                    html! { (labels::item_status(stored.status)) },
                ));
            }
            if parsed.due != stored.due {
                rows.push((
                    "Due",
                    html! { (parsed.due.map(|date| date.to_string()).unwrap_or_default()) },
                    html! { (stored.due.map(|date| date.to_string()).unwrap_or_default()) },
                ));
            }
            if parsed.due_time != stored.due_time {
                rows.push((
                    "Due time",
                    html! { (parsed.due_time.map(|time| time.to_string()).unwrap_or_default()) },
                    html! { (stored.due_time.map(|time| time.to_string()).unwrap_or_default()) },
                ));
            }
        }
        None => {
            // each typed field parses on its own — a field that
            // parses compares its value and stands in typed form; one that
            // does not still compares its raw text against the form's own
            // writing and stands as text.
            match ItemStatus::parse(&fields.status) {
                Ok(status) if status != stored.status => rows.push((
                    "Status",
                    html! { (labels::item_status(status)) },
                    html! { (labels::item_status(stored.status)) },
                )),
                Ok(_) => {}
                Err(_) if fields.status.trim() != form.status => {
                    // the stored side stands as its
                    // label, never the raw name.
                    rows.push((
                        "Status",
                        html! { (fields.status) },
                        html! { (labels::item_status(stored.status)) },
                    ))
                }
                Err(_) => {}
            }
            match parse_optional::<Date>(&fields.due) {
                Ok(due) if due != stored.due => rows.push((
                    "Due",
                    html! { (due.map(|date| date.to_string()).unwrap_or_default()) },
                    html! { (stored.due.map(|date| date.to_string()).unwrap_or_default()) },
                )),
                Ok(_) => {}
                Err(()) if fields.due.trim() != form.due => {
                    rows.push(("Due", html! { (fields.due) }, html! { (form.due) }))
                }
                Err(()) => {}
            }
            match parse_optional::<Time>(&fields.due_time) {
                Ok(time) if time != stored.due_time => rows.push((
                    "Due time",
                    html! { (time.map(|time| time.to_string()).unwrap_or_default()) },
                    html! { (stored.due_time.map(|time| time.to_string()).unwrap_or_default()) },
                )),
                Ok(_) => {}
                Err(()) if fields.due_time.trim() != form.due_time => rows.push((
                    "Due time",
                    html! { (fields.due_time) },
                    html! { (form.due_time) },
                )),
                Err(()) => {}
            }
        }
    }
    if trimmed(&fields.waiting_on) != stored.waiting_on {
        rows.push((
            "Waiting on",
            html! { (fields.waiting_on) },
            html! { (stored.waiting_on.clone().unwrap_or_default()) },
        ));
    }
    if trimmed(&fields.url) != stored.url {
        rows.push((
            "Link",
            html! { (fields.url) },
            html! { (stored.url.clone().unwrap_or_default()) },
        ));
    }
    if trimmed(&fields.price) != stored.price {
        rows.push((
            "Price",
            html! { (fields.price) },
            html! { (stored.price.clone().unwrap_or_default()) },
        ));
    }
    let topics = match parsed {
        Some(parsed) => Ok(parsed.topics.clone()),
        None => parse_topics(&fields.topics),
    };
    match topics {
        Ok(topics) if topics != stored.topics => rows.push((
            "Topics",
            html! { (fields.topics) },
            html! { (stored.topics.iter().map(|topic| topic.as_str()).collect::<Vec<_>>().join(", ")) },
        )),
        Ok(_) => {}
        Err(_) if fields.topics.trim() != form.topics => rows.push((
            "Topics",
            html! { (fields.topics) },
            html! { (form.topics) },
        )),
        Err(_) => {}
    }
    rows
}

/// The engine's body normalization: CRLF and lone CR become LF.
fn normalize(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n")
}

/// Trimmed text; an empty result is `None`, the way the engine trims optional
/// text.
fn trimmed(raw: &str) -> Option<String> {
    let text = raw.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// The page a sensitive item answers with when the session's toggle is off:
/// the one sentence, no title, body or other field of the item. The status is
/// the caller's — the toggle-off 403, and the conflict a sensitive item raises
/// keeps its 409: an item that became sensitive between
/// the route's read and the engine's never shows its stored text.
pub fn sensitive_page(ctx: &Ctx, status: StatusCode) -> Response {
    let body = html! {
        h1 { "Edit item" }
        p { "This item is sensitive. Turn on “Sensitive” at the top of the page to edit it." }
    };
    (
        status,
        layout::page(ctx, "Edit item", Some(Nav::Items), body),
    )
        .into_response()
}

/// The 404 page a removed item answers with, on GET and POST alike.
pub fn removed_page(ctx: &Ctx) -> Response {
    let body = html! {
        h1 { "Edit item" }
        p { "That item is removed and cannot be edited." }
    };
    (
        StatusCode::NOT_FOUND,
        layout::page(ctx, "Edit item", Some(Nav::Items), body),
    )
        .into_response()
}

/// The 422 a refused one-press status answers with: the fixed sentence
/// the caller names — a status the kind does not have, `removed`, a repeating
/// item's status — no item text, and nothing was written.
pub fn refused_page(ctx: &Ctx, text: &str) -> Response {
    let body = html! {
        h1 { "Change status" }
        p { (text) }
    };
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        layout::page(ctx, "Item", Some(Nav::Items), body),
    )
        .into_response()
}
