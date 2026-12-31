//! The settings history page: `GET /settings/history` — the newest
//! [`LIMIT`] logged settings changes, newest first, each with its time in the
//! user's zone ([`fmt::local`](crate::fmt::local), the shared format), who, the
//! section (a link), what it was ([`ChangeKind`]), its masked diff lines and an
//! Undo button posting the full change id to `POST /settings/undo`
//! ([`crate::pages::settings::undo`]). A change with no diff entry shows no diff
//! lines. No apply link stands here: the pending bar comes from the
//! layout while changes wait, and the quiet "Restart Letopis…" link stands on
//! the index. Empty: "No settings changes yet." Every value is escaped by maud;
//! the section link is percent-encoded like the settings index's.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::admin::{ChangeKind, DiffLine, SettingsChangeDiff, SettingsChangeView};
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list_compact};
use crate::pages::internal_error;
use crate::percent;
use crate::session_mw::Current;
use crate::state::WebState;

/// The number of changes the page shows.
const LIMIT: u32 = 100;

/// The history page's route: the static `/settings/history` beats the
/// `{section}` capture (axum 0.8 prefers the static segment).
pub fn routes() -> Router<WebState> {
    Router::new().route("/settings/history", get(history_page))
}

/// `GET /settings/history`: the newest changes with their diffs, joined by id.
pub async fn history_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let history = match state.admin.settings_history(LIMIT).await {
        Ok(history) => history,
        Err(error) => return internal_error("settings history", &error),
    };
    let diffs = match state.admin.settings_diffs(LIMIT).await {
        Ok(diffs) => diffs,
        Err(error) => return internal_error("settings history", &error),
    };
    let now = state.deps.clock.now();
    let ctx = Ctx::from_current(&current, now, "/settings/history");
    let tz = state.deps.clock.time_zone();
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = html! {
        h1 { "Settings history" }
        @if history.is_empty() {
            p { "No settings changes yet." }
        } @else {
            (rows(&history, &diffs, &csrf, now, &tz))
        }
    };
    layout::page(&ctx, "Settings history", Some(Nav::Settings), body).into_response()
}

/// One row per change (through the one list component's compact
/// variant): time, by, section (link), summary, diff lines and the
/// Undo button — the form keeps its own names. The diff of a change is
/// the one with its id; a change with no diff entry shows none.
fn rows(
    history: &[SettingsChangeView],
    diffs: &[SettingsChangeDiff],
    csrf: &str,
    now: Timestamp,
    tz: &TimeZone,
) -> Markup {
    let cols = [
        Col::new("When", Role::Date),
        Col::new("By", Role::Text),
        Col::new("Section", Role::Title),
        Col::new("What", Role::Status),
        Col::new("Change", Role::Text),
        Col::new("", Role::Actions),
    ];
    let rows: Vec<Vec<Markup>> = history
        .iter()
        .map(|change| {
            vec![
                fmt::date_cell(change.at, now, tz),
                html! {
                    @if let Some(words) = labels::change_by(&change.by) {
                        (words)
                    } @else {
                        code { (change.by) }
                    }
                },
                html! {
                    a href=(format!("/settings/{}", percent::encode(&change.section))) {
                        (labels::section_label(&change.section))
                    }
                },
                html! { (kind_text(&change.kind)) },
                diff_lines(lines_of(&change.id, diffs)),
                undo_form(&change.id, csrf),
            ]
        })
        .collect();
    list_compact("Changes", &cols, rows)
}

/// The diff lines of one change: the entry with its id, or none.
fn lines_of<'a>(id: &str, diffs: &'a [SettingsChangeDiff]) -> &'a [DiffLine] {
    diffs
        .iter()
        .find(|diff| diff.id == id)
        .map_or(&[], |diff| diff.lines.as_slice())
}

/// The change's summary: "Saved", "Removed", or `undo of <short_id>`.
fn kind_text(kind: &ChangeKind) -> String {
    match kind {
        ChangeKind::Set => "Saved".to_string(),
        ChangeKind::Unset => "Removed".to_string(),
        ChangeKind::UndoOf { short_id } => format!("undo of {short_id}"),
    }
}

/// The diff lines as one preformatted block in words:
/// `Added k: v`, `Removed k: v`, `Changed k: a → b` — one line per change.
/// Nothing for no lines: the change keeps its row and its Undo.
fn diff_lines(lines: &[DiffLine]) -> Markup {
    if lines.is_empty() {
        return Markup::default();
    }
    let mut text = String::new();
    for line in lines {
        match line {
            DiffLine::Added { path, value } => {
                text.push_str(&format!("Added {path}: {value}\n"));
            }
            DiffLine::Removed { path, value } => {
                text.push_str(&format!("Removed {path}: {value}\n"));
            }
            DiffLine::Changed { path, from, to } => {
                text.push_str(&format!("Changed {path}: {from} → {to}\n"));
            }
        }
    }
    html! {
        pre class="change-diff" { (text.trim_end()) }
    }
}

/// The row's Undo button: the full change id and the session's CSRF token post
/// to `/settings/undo`.
fn undo_form(change: &str, csrf: &str) -> Markup {
    html! {
        form method="post" action="/settings/undo" class="row-undo" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="change" value=(change);
            button type="submit" class="btn btn-small btn-secondary" { "Undo" }
        }
    }
}
