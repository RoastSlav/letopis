//! The change log list: `GET /log` — the runs, newest first,
//! grouped by the user's day under sticky day headings ("Today", "Yesterday",
//! else `Tue 2026-12-08`); each day's runs are rows through the one list
//! component — the kind's label (and the first changed item's title when there
//! is one and it may be shown), the time only, the change count and the
//! "Undone" tag. The kind filter is a select — "Show", "Everything" first,
//! every [`RunKind::ALL`] after — and the old `?kind=` addresses keep working;
//! an empty `kind` is every kind. `Show more` below doubles the limit to at
//! most [`MAX_LIMIT`]. Read-only: the undo buttons live in
//! [`crate::pages::log_undo`].

use std::collections::HashMap;

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::Query;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::ToSpan;
use jiff::tz::TimeZone;
use letopis_core::change::{ChangeRecord, RunKind, RunSummary};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::Item;
use maud::{Markup, html};
use serde::Deserialize;

use crate::errors;
use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list};
use crate::pages::internal_error;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;

/// The list's page size when the query carries none.
const DEFAULT_LIMIT: u32 = 50;

/// The cap on the list size and on what `Show more` may ask for.
const MAX_LIMIT: u32 = 500;

/// The title characters a row's first item shows ([`fmt::cut`]), the run
/// page's own cut.
const TITLE_CHARS: usize = 80;

/// The `?kind=` and `?limit=` of the list, as plain text: a `limit` that does
/// not parse reads as the default, an unknown `kind` is the 400 of its own and
/// an empty one is every kind.
#[derive(Deserialize)]
struct LogQuery {
    /// The kind filter's name; absent or empty means every kind.
    kind: Option<String>,
    /// The list size; absent means [`DEFAULT_LIMIT`].
    limit: Option<String>,
}

/// The list's route: `GET /log`. It lives in `protected` like every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/log", get(log_page))
}

/// `GET /log?kind=<name>&limit=<n>`: the runs, newest first, at most `limit`
/// of them, grouped by the user's day. A `kind` [`RunKind::from_name`] does
/// not know is `400`; a store failure is the plain 500 ([`internal_error`]).
async fn log_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<LogQuery>,
) -> Response {
    let limit = params
        .limit
        .as_deref()
        .and_then(|limit| limit.parse().ok())
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT);
    let kind = match params.kind.as_deref() {
        // an empty `kind` is absent — every kind, never the 400 of an
        // unknown one.
        None => None,
        Some("") => None,
        Some(name) => match RunKind::from_name(name) {
            Some(kind) => Some(kind),
            None => return errors::Refusal::new("Unknown run kind.").into_response(),
        },
    };
    let runs = match state.deps.store.recent_runs(kind, limit).await {
        Ok(runs) => runs,
        Err(error) => return internal_error("log", &error),
    };
    // what the rows were about, in two batched reads — the runs' change
    // rows, then the items the first changed one of each names. A run whose
    // first such row may not be shown gets no title at all, and the next row
    // is not tried.
    let run_ids: Vec<RunId> = runs.iter().map(|run| run.run).collect();
    let records = match state.deps.store.runs_changes(&run_ids).await {
        Ok(records) => records,
        Err(error) => return internal_error("log", &error),
    };
    let mut first: HashMap<RunId, &ChangeRecord> = HashMap::new();
    for record in &records {
        if record.item.is_some() && !first.contains_key(&record.run) {
            first.insert(record.run, record);
        }
    }
    let ids: Vec<ItemId> = first.values().filter_map(|record| record.item).collect();
    let items = match state.deps.store.items_by_id(&ids).await {
        Ok(items) => items,
        Err(error) => return internal_error("log", &error),
    };
    let by_id: HashMap<ItemId, &Item> = items.iter().map(|item| (item.id, item)).collect();
    let titles: HashMap<RunId, String> = runs
        .iter()
        .filter_map(|run| {
            let record = first.get(&run.run)?;
            let item = record.item.and_then(|id| by_id.get(&id).copied());
            if !sens::row_shown(&current, record, item) {
                return None;
            }
            Some((run.run, fmt::cut(&item?.title, TITLE_CHARS)))
        })
        .collect();
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(
        &current,
        now,
        uri.path_and_query().map_or("/log", |pq| pq.as_str()),
    );
    let body = html! {
        h1 { "Log" }
        (filters(kind))
        @if runs.is_empty() {
            (empty_line(kind, limit))
        } @else {
            (days(&runs, &titles, now, &tz))
        }
        @if limit < MAX_LIMIT
            && u32::try_from(runs.len()).is_ok_and(|count| count == limit)
        {
            (show_more(limit, kind))
        }
    };
    layout::page(&ctx, "Log", Some(Nav::Log), body).into_response()
}

/// The empty state of the log: "Nothing has changed yet." when
/// no run exists at all, "No changes of this kind." with "Show all" when the
/// filter holds none.
fn empty_line(kind: Option<RunKind>, limit: u32) -> Markup {
    match kind {
        None => crate::list::empty(
            "Nothing has changed yet.",
            "Every change Letopis makes will be listed here, with an undo.",
            None,
        ),
        Some(_) => crate::list::empty(
            "No changes of this kind.",
            "",
            Some(("Show all", &href(None, limit))),
        ),
    }
}

/// Text in plain words: `_` a space. The op names on the run page read this
/// way (moved the kind labels to [`labels`](crate::labels)).
pub(crate) fn plain_words(text: &str) -> String {
    text.replace('_', " ")
}

/// The kind in plain words: what the run did, from [`labels::run`] —
/// not the database name.
fn plain(kind: RunKind) -> String {
    labels::run(kind).to_string()
}

/// The list href for a kind filter and a limit: `/log?kind=<name>&limit=<n>`,
/// or `/log?limit=<n>` for every kind.
fn href(kind: Option<&str>, limit: u32) -> String {
    match kind {
        Some(name) => format!("/log?kind={name}&limit={limit}"),
        None => format!("/log?limit={limit}"),
    }
}

/// The kind filter: a select — "Show" with "Everything" first and
/// every [`RunKind::ALL`] after, their words from [`labels::run`] — and its
/// button. The select posts the names the old links carried, so the old
/// `?kind=` addresses keep working (the options come from the enum).
fn filters(kind: Option<RunKind>) -> Markup {
    html! {
        form method="get" action="/log" class="filters" {
            label {
                "Show"
                select name="kind" {
                    option value="" selected[kind.is_none()] { "Everything" }
                    @for entry in RunKind::ALL {
                        option value=(entry.as_str()) selected[kind == Some(entry)] {
                            (labels::run(entry))
                        }
                    }
                }
            }
            button type="submit" class="btn btn-secondary" { "Filter" }
        }
    }
}

/// The runs grouped by the user's day: each day a sticky `h2` —
/// "Today", "Yesterday" — the user's zone, not UTC's — else the weekday and
/// the date, `Tue 2026-12-08` — over that day's rows. The runs arrive newest
/// first, so a day's rows are contiguous and each group keeps that order.
fn days(
    runs: &[RunSummary],
    titles: &HashMap<RunId, String>,
    now: Timestamp,
    tz: &TimeZone,
) -> Markup {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let mut groups: Vec<(String, Vec<&RunSummary>)> = Vec::new();
    for run in runs {
        let heading = day_heading(run.at.to_zoned_datetime(tz.clone()).date(), today);
        match groups.last_mut() {
            Some((held, group)) if *held == heading => group.push(run),
            _ => groups.push((heading, vec![run])),
        }
    }
    html! {
        @for (heading, group) in &groups {
            div class="log-day" {
                h2 { (heading) }
                (list("Runs", &cols(), rows(group, titles, tz)))
            }
        }
    }
}

/// A day's heading: "Today", "Yesterday" — the user's zone, not
/// UTC's — else the weekday and the date, `Tue 2026-12-08`.
fn day_heading(date: jiff::civil::Date, today: jiff::civil::Date) -> String {
    if date == today {
        "Today".to_string()
    } else if today.checked_sub(1.day()).ok() == Some(date) {
        "Yesterday".to_string()
    } else {
        date.strftime("%a %Y-%m-%d").to_string()
    }
}

/// The list's columns: `What | When | Changes | State` — the label
/// each cell carries and the role that gives it its look.
fn cols() -> Vec<Col> {
    vec![
        Col::new("What", Role::Title),
        Col::new("When", Role::Date),
        Col::new("Changes", Role::Num),
        Col::new("State", Role::Status),
    ]
}

/// One day's rows through the one list component: What is the kind's
/// label linking to the run page, with the first changed item's title after
/// it when the run has one ([`days`]' titles); When is the time only, as one
/// `<time>`; Changes the count; State the "Undone" tag when the whole run was
/// undone, and empty otherwise — the phone does not show an empty cell.
fn rows(runs: &[&RunSummary], titles: &HashMap<RunId, String>, tz: &TimeZone) -> Vec<Vec<Markup>> {
    runs.iter()
        .map(|run| {
            let label = html! {
                a href=(format!("/log/{}", run.run)) { (plain(run.kind)) }
            };
            let what = match titles.get(&run.run) {
                Some(title) => html! { (label) " · " (title) },
                None => label,
            };
            vec![
                what,
                time_cell(run.at, tz),
                html! { (run.changes) },
                if run.undone {
                    html! { "Undone" }
                } else {
                    Markup::default()
                },
            ]
        })
        .collect()
}

/// A row's time: the time only, as one non-wrapping `<time>` — the
/// day rides in the heading above, and the full local date and time in
/// `datetime`.
fn time_cell(at: Timestamp, tz: &TimeZone) -> Markup {
    let zoned = at.to_zoned_datetime(tz.clone());
    let time = zoned.strftime("%H:%M").to_string();
    let datetime = zoned.strftime("%Y-%m-%dT%H:%M").to_string();
    html! {
        time datetime=(datetime) { (time) }
    }
}

/// `Show more`, below the list when it is as long as the limit: the link
/// doubles the limit, capped at [`MAX_LIMIT`]. No link when the limit is
/// already the maximum (the link would point at the same page).
fn show_more(limit: u32, kind: Option<RunKind>) -> Markup {
    let next = limit.saturating_mul(2).min(MAX_LIMIT);
    html! {
        p {
            a href=(href(kind.map(|kind| kind.as_str()), next)) { "Show more" }
        }
    }
}
