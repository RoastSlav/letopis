//! The passive history page: `GET /history?q=&kind=&since=&until=` —
//! the search over the records the collector saved (browsing, files, chat exports).
//! Every record is `Sensitive`, so with the session's toggle off the page
//! holds the sentence and the "Show sensitive things" button — like the inbox and
//! the item page — that turns it on and comes back to this address (what was in it,
//! kept only within [`safe_next`]); the store is never asked. With it on, the heading
//! and the intro stand above the search form — the search field on its own line,
//! then Kind / Since / Until / Search — and the query goes to
//! `letopis_engine::api_reads::history`. The page itself checks every non-empty date
//! with [`jiff::civil::Date`]: a bad one is told at its field, its typed text kept
//! in a text input, and the status stays 400; the engine's other errors stand under
//! the whole form. The kind select reads its options from [`PassiveKind::ALL`] and
//! their words from [`labels::passive_kind`].

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::tz::TimeZone;
use letopis_core::passive::PassiveKind;
use letopis_engine::api_reads::{HistoryRecord, HistoryRequest, history};
use letopis_engine::error::EngineError;
use maud::{Markup, html};
use serde::Deserialize;

use crate::fmt;
use crate::icons;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::login::safe_next;
use crate::message::{Kind, Message};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// How many records a search asks for; the engine clamps its limit the same way
/// and the hint names the number.
const LIMIT: u32 = 20;

/// The most characters of a record's text the page shows ([`fmt::cut`]).
const TEXT_CHARS: usize = 400;

/// The sentence the switched-off page carries: no form, nothing else —
/// the button below it turns the switch on and comes back here.
const OFF_SENTENCE: &str = "Saved history is sensitive. Show sensitive things to search it.";

/// The intro under the heading when the switch is on: what the page
/// holds, in one line.
const INTRO: &str = "What your computers saw: pages, files, folders. Search it here.";

/// The message under a bad date: the edit form's own words — the
/// picker or the exact shape, nothing about what was typed.
const BAD_DATE: &str = "This is not a date. Use the picker or YYYY-MM-DD.";

/// The `?q=`, `?kind=`, `?since=` and `?until=` of the search, as plain text: the
/// engine validates the kind and the dates, and the page only echoes them back.
#[derive(Deserialize)]
struct HistoryQuery {
    /// The words to look for.
    q: Option<String>,
    /// The kind filter's wire name; absent or empty means every kind.
    kind: Option<String>,
    /// The first day (`YYYY-MM-DD`); the engine validates it.
    since: Option<String>,
    /// The last day (`YYYY-MM-DD`); the engine validates it.
    until: Option<String>,
}

/// The history page's route: `GET /history`. It lives in `protected` like every
/// page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/history", get(history_page))
}

/// `GET /history?q=&kind=&since=&until=`: the search form and its results. The
/// sensitivity check is the handler's first statement — the records are sensitive
/// by definition, so without the toggle the store is never asked and the
/// sentence and the button alone stand. Then the dates: each non-empty one
/// is checked here with [`jiff::civil::Date`], and a bad one is told at its field,
/// the typed text kept, at 400. A query the engine refuses (words, kind, a window
/// it cannot use) is 400 with its own sentence under the whole form; a store failure
/// is the plain 500 ([`internal_error`]).
async fn history_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<HistoryQuery>,
) -> Response {
    // The request's own path and query: the nav's
    // "Sensitive" toggle posts back here with the filters intact.
    let path = uri.path_and_query().map_or("/history", |pq| pq.as_str());
    let now = state.deps.clock.now();
    // The sensitivity check is the handler's first statement: the records are
    // sensitive by definition, so without the toggle the store is never
    // asked and the sentence and the button alone stand.
    if !current.view.show_sensitive {
        let ctx = Ctx::from_current(&current, now, path);
        let body = html! {
            h1 { "History" }
            (Message::new(Kind::Note, html! { (OFF_SENTENCE) }).render())
            (reveal(&current, path))
        };
        return layout::page(&ctx, "History", Some(Nav::History), body).into_response();
    }
    let tz = state.deps.clock.time_zone();
    // the page checks every non-empty date itself — an empty one is
    // absent, and a bad one stands at its field, typed text kept, at 400. The
    // engine never hears a date the page has refused.
    let since = date_param(&params.since);
    let until = date_param(&params.until);
    let since_bad = since.is_some_and(date_bad);
    let until_bad = until.is_some_and(date_bad);
    let ctx = Ctx::from_current(&current, now, path);
    if since_bad || until_bad {
        let body = html! {
            h1 { "History" }
            p class="muted" { (INTRO) }
            (form(&params, since_bad, until_bad))
        };
        return (
            StatusCode::BAD_REQUEST,
            layout::page(&ctx, "History", Some(Nav::History), body),
        )
            .into_response();
    }
    let Some(query) = params
        .q
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty())
    else {
        let body = html! {
            h1 { "History" }
            p class="muted" { (INTRO) }
            (form(&params, false, false))
        };
        return layout::page(&ctx, "History", Some(Nav::History), body).into_response();
    };
    let request = HistoryRequest {
        query: query.to_string(),
        kind: params
            .kind
            .as_deref()
            .filter(|kind| !kind.is_empty())
            .map(str::to_string),
        since: since.map(str::to_string),
        until: until.map(str::to_string),
        limit: Some(LIMIT),
    };
    match history(&state.deps, true, request).await {
        Err(EngineError::Invalid(text)) => {
            let body = html! {
                h1 { "History" }
                p class="muted" { (INTRO) }
                (form(&params, false, false))
                (Message::new(Kind::Error, html! { (text) }).render())
            };
            (
                StatusCode::BAD_REQUEST,
                layout::page(&ctx, "History", Some(Nav::History), body),
            )
                .into_response()
        }
        Err(error) => internal_error("history", &error),
        Ok(records) => {
            let body = html! {
                h1 { "History" }
                p class="muted" { (INTRO) }
                (form(&params, false, false))
                // no "0 records" above the empty
                // sentence — the count stands only over results.
                @if !records.is_empty() {
                    (count_line(records.len()))
                }
                (results(&records, &tz))
            };
            layout::page(&ctx, "History", Some(Nav::History), body).into_response()
        }
    }
}

/// One date field's typed value: trimmed, and empty is absent ([`None`]) — the
/// form sends `since=&until=` for fields left empty, and an empty date is no
/// date at all.
fn date_param(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Whether a typed date is bad: it must parse as a
/// civil date **and** come back as the exact `YYYY-MM-DD` it was typed —
/// `20261208` and `2026-12-08T10:00` parse in jiff, but the engine and the
/// picker know only the extended form, so the typed text stands and the field
/// says why.
fn date_bad(text: &str) -> bool {
    text.parse::<jiff::civil::Date>()
        .map_or(true, |date| date.to_string() != text)
}

/// The form that turns the switch on and comes back here: the button
/// of the inbox and item page's notice. `next` keeps what was in the address
/// (`q`, `kind`, the dates) only within [`safe_next`]'s limit; a refused one
/// keeps only the part before `?`, the plain history page.
fn reveal(current: &Current, path: &str) -> Markup {
    let next = if safe_next(path) == path {
        path.to_string()
    } else {
        path.split_once('?')
            .map_or(path, |(head, _)| head)
            .to_string()
    };
    html! {
        form method="post" action="/session/sensitive" class="inbox-reveal" {
            input type="hidden" name="csrf" value=(current.view.csrf_token.as_str());
            input type="hidden" name="on" value="1";
            input type="hidden" name="next" value=(next);
            button type="submit" class="btn btn-secondary" { "Show sensitive things" }
        }
    }
}

/// The search form (GET, no CSRF): `q` (text, required for a search)
/// on its own line, then Kind / Since / Until / Search on one, bottom-aligned
/// at one height. The kind select is `All` plus every [`PassiveKind::ALL`],
/// their words from [`labels::passive_kind`]; every typed value is
/// echoed back through maud's escaping, and a bad date stands in its own box
/// below ([`date_field`]).
fn form(params: &HistoryQuery, since_bad: bool, until_bad: bool) -> Markup {
    let kind = params.kind.as_deref().filter(|kind| !kind.is_empty());
    html! {
        form method="get" action="/history" class="filters history-form" {
            label class="history-search" {
                "Search"
                input type="text" name="q" value=(params.q.as_deref().unwrap_or("")) required;
            }
            label class="history-kind" {
                "Kind"
                select name="kind" {
                    option value="" selected[kind.is_none()] { "All" }
                    @for entry in PassiveKind::ALL {
                        option value=(entry.as_wire()) selected[kind == Some(entry.as_wire())] {
                            (labels::passive_kind(entry))
                        }
                    }
                }
            }
            (date_field("since", "Since", &params.since, since_bad))
            (date_field("until", "Until", &params.until, until_bad))
            button type="submit" class="btn btn-primary" { "Search" }
        }
    }
}

/// One date field's box: the label with its control, then — when the
/// typed date is bad — the message **outside** the label under it, the edit
/// form's own error line (`.edit-field >.is-bad`). A good date keeps the
/// picker; a bad one stands in a text input with its typed text, so the user
/// sees and fixes what they wrote.
fn date_field(name: &str, label: &str, typed: &Option<String>, bad: bool) -> Markup {
    let value = typed.as_deref().unwrap_or("");
    let control = if bad {
        html! {
            input type="text" name=(name) value=(value)
                aria-invalid="true"
                aria-describedby=(format!("{name}-error"));
        }
    } else {
        html! { input type="date" name=(name) value=(value); }
    };
    html! {
        div class="edit-field" {
            label { (label) (control) }
            @if bad {
                p class="is-bad" id=(format!("{name}-error")) {
                    (icons::alert_circle())
                    " "
                    (BAD_DATE)
                }
            }
        }
    }
}

/// The line between the form and the results: how many records the search found,
/// the count and the [`fmt::plural`] noun. It tells an empty search apart from
/// an unsearched one.
fn count_line(found: usize) -> Markup {
    let text = format!(
        "{} {}",
        found,
        fmt::plural(found as u64, "record", "records")
    );
    html! {
        p { (text) }
    }
}

/// The results: one record per `<article>` — the title (weight 600),
/// then the muted "kind · date · place" line, then the record text cut to
/// [`TEXT_CHARS`] characters. Nothing when no record matches; the narrow hint
/// when [`LIMIT`] came back.
fn results(records: &[HistoryRecord], tz: &TimeZone) -> Markup {
    if records.is_empty() {
        return html! {
            p { "Nothing in the saved history for that." }
        };
    }
    let full = records.len() >= LIMIT as usize;
    html! {
        @for record in records {
            article class="record history-record" {
                // a record without a title starts with
                // its line — no empty heading stands above it.
                @if !record.title.is_empty() {
                    h3 { (record.title) }
                }
                p class="muted" {
                    (labels::passive_kind(record.kind))
                    " · "
                    (fmt::local(record.at, tz))
                    " · "
                    (place(&record.location))
                }
                p { (fmt::cut(&record.text, TEXT_CHARS)) }
            }
        }
        @if full {
            p {
                (format!(
                    "Showing up to {LIMIT} of the best matches; narrow the search to see others."
                ))
            }
        }
    }
}

/// The record's place: a link only when [`url::Url`] parses it with an `http`
/// or `https` scheme — `rel="noreferrer noopener"` — and text in `<code>`
/// otherwise: records come from collectors, so a `javascript:`, `file:` or
/// `data:` location is never a link.
fn place(location: &str) -> Markup {
    let web =
        url::Url::parse(location).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"));
    if web {
        html! {
            a href=(location) rel="noreferrer noopener" { (location) }
        }
    } else {
        html! { code { (location) } }
    }
}
