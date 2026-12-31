//! The never-processed captures: `GET /captures/unprocessed` —
//! the saved messages the queue never got to, every pending capture
//! that was not imported, of any source, newest first, at most [`ROWS_SHOWN`]
//! rows with "and N more"; with the show-sensitive switch on, the first
//! [`TEXT_CHARS`] characters of each message join the time and the source —
//! off, every row carries the time and the source only, a message that was
//! never processed has no level yet. When there are none, the empty state says
//! "Every message was processed." with the link to Home. The button "Process
//! them now" (`btn-primary`) and Cancel stand in the question pages' look
//! ([`crate::pages::confirm`]'s `.confirm-text`, `.confirm-actions`); the text
//! says how many and what will happen — receipts and answers may be sent to
//! Discord or Telegram. `POST /captures/unprocessed` needs CSRF and the hidden
//! `confirm=yes`, then [`Intake::queue_unprocessed`](letopis_engine::intake::Intake::queue_unprocessed)
//! — the same call as `letopis captures unprocessed --queue` — and lands on
//! Home with the count the call returned. A `POST` without `confirm=yes`
//! changes nothing and leads back here, as the other four do since.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use maud::{Markup, html};
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{self, Col, Role, list};
use crate::login::form_or_400;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// How many rows the list shows; the rest read "and N more".
const ROWS_SHOWN: usize = 50;

/// How much of a message's text the list shows, with the switch on: the first
/// [`TEXT_CHARS`] characters.
const TEXT_CHARS: usize = 200;

/// The never-processed routes: the page and its one `POST`. They live in
/// `protected` like every route that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/captures/unprocessed", get(page).post(process))
}

/// `GET /captures/unprocessed`: the list, the empty state, the confirm text and
/// the button. The store's oldest-first list is reversed — newest first.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let captures = match state.deps.store.unprocessed_captures(0).await {
        Ok(captures) => captures,
        Err(error) => return internal_error("captures unprocessed", &error),
    };
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, "/captures/unprocessed");
    let show_sensitive = ctx
        .session
        .as_ref()
        .is_some_and(|session| session.show_sensitive);
    let body = if captures.is_empty() {
        html! {
            h1 { "Never processed" }
            (list::empty(
                "Every message was processed.",
                "",
                Some(("Go home", "/")),
            ))
        }
    } else {
        let more = captures.len().saturating_sub(ROWS_SHOWN);
        let rows: Vec<Vec<Markup>> = captures
            .iter()
            .rev()
            .take(ROWS_SHOWN)
            .map(|capture| row(capture, now, &tz, show_sensitive))
            .collect();
        html! {
            h1 { "Never processed" }
            (list(
                "Messages never processed",
                &columns(show_sensitive),
                rows,
            ))
            @if more > 0 {
                p class="empty" { "and " (more) " more" }
            }
            (confirm(&ctx, captures.len()))
        }
    };
    layout::page(&ctx, "Never processed", Some(Nav::Status), body).into_response()
}

/// The confirm block: the question pages' look —
/// `.confirm-text` saying how many and what will happen, `.confirm-actions`
/// with the button and Cancel back to Home. The form posts itself with the
/// hidden `confirm=yes` and the session's CSRF token.
fn confirm(ctx: &Ctx, count: usize) -> Markup {
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let n = u64::try_from(count).unwrap_or(0);
    html! {
        p class="confirm-text" {
            (n) " " (fmt::plural(n, "message", "messages"))
            " will be queued for processing. Processing may send receipts and answers to Discord or Telegram."
        }
        div class="confirm-actions" {
            form method="post" action="/captures/unprocessed" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-primary" { "Process them now" }
            }
            a class="btn btn-quiet" href="/" { "Cancel" }
        }
    }
}

/// The columns: the time as the row's heading and the source beside it; the
/// message's text only with the switch on.
fn columns(show_sensitive: bool) -> Vec<Col> {
    let mut cols = vec![
        Col::new("When", Role::Title),
        Col::new("Source", Role::Text),
    ];
    if show_sensitive {
        cols.push(Col::new("Message", Role::Text));
    }
    cols
}

/// One row: the local time, the source's plain words, and — with the switch on
/// — the message's text cut to [`TEXT_CHARS`].
fn row(capture: &Capture, now: Timestamp, tz: &TimeZone, show_sensitive: bool) -> Vec<Markup> {
    let mut cells = vec![
        fmt::date_cell(capture.input.said_at, now, tz),
        html! { (labels::capture_source(capture.input.source)) },
    ];
    if show_sensitive {
        cells.push(html! { (fmt::cut(&capture.input.raw_text, TEXT_CHARS)) });
    }
    cells
}

/// The process form body: the CSRF token and the confirm field.
#[derive(Deserialize)]
pub struct ProcessForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The confirm field: `"yes"`; anything else is the "Nothing was changed:
    /// the question was not answered." flash back to this page.
    pub confirm: Option<String>,
}

/// `POST /captures/unprocessed`: CSRF first, then the confirm field — without
/// `yes`, nothing changed and the flash leads back here — then the engine's
/// `queue_unprocessed`, the same call as the CLI's `--queue`: the capture's own
/// key, so pressing twice queues nothing twice. Home carries the count the call
/// returned; 0 reads "Nothing was left to process."
pub async fn process(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<ProcessForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if form.confirm.as_deref() != Some("yes") {
        tracing::debug!(outcome = "refused", "web: captures unprocessed");
        return flash::redirect(
            "/captures/unprocessed",
            FlashKind::Error,
            "Nothing was changed: the question was not answered.",
        );
    }
    let intake = letopis_engine::intake::Intake::new(state.deps.clone());
    match intake.queue_unprocessed(state.deps.clock.now()).await {
        Ok(0) => {
            tracing::debug!(outcome = "done", "web: captures unprocessed");
            flash::redirect("/", FlashKind::Ok, "Nothing was left to process.")
        }
        Ok(queued) => {
            tracing::debug!(outcome = "done", "web: captures unprocessed");
            let n = u64::from(queued);
            flash::redirect(
                "/",
                FlashKind::Ok,
                &format!(
                    "{n} {} being processed.",
                    fmt::plural(n, "message is", "messages are")
                ),
            )
        }
        Err(error) => internal_error("captures unprocessed", &error),
    }
}
