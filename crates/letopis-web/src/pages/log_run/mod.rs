//! The run page: `GET /log/{run}` — what changed in one run, in words,
//! with the undo in reach. The heading is the run's label with the first
//! changed item's title when it may be shown, then the time and — when the
//! capture may be shown and no row of the run hides — "From: " with the first
//! characters of the message; no capture id, no run id. The rows read
//! [`rows`]: the change's sentence with the item's title as its link, up to
//! three changed-field lines, the muted reason and the closed "Raw details";
//! a hidden row reads "A sensitive change" and keeps its undo. When a row
//! hides, one line above the list says "Some changes are sensitive." with the
//! inbox's reveal button. The undo POSTs live in [`crate::pages::log_undo`].

mod fields;
mod heading;
mod rows;

use std::collections::HashMap;
use std::str::FromStr;

use axum::Router;
use axum::extract::Extension;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::collection::Collection;
use letopis_core::ids::{CollectionId, ItemId, PageId, RunId};
use letopis_core::item::Item;
use letopis_core::pages::KnowledgePage;
use letopis_engine::undo::Lowered;
use maud::{Markup, html};
use serde::Deserialize;

use crate::fmt;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list};
use crate::message::{Kind, Message};
use crate::pages::internal_error;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;

/// The title characters the heading and the row's title line show
/// ([`fmt::cut`]).
pub(super) const TITLE_CHARS: usize = 80;

/// The `?done=` of the run page: what an undo redirected back with — digits
/// (how many rows), the literal `already`, the literal `changed`, or
/// nothing. With `&run=` the run that blocks and `&lowered=` the
/// count of items an undo took off the sensitive mark; both are read as
/// numbers or ids and never echoed as text.
#[derive(Deserialize)]
pub struct RunQuery {
    /// The undo's result; anything else is ignored, never echoed.
    pub done: Option<String>,
    /// The run a refused undo named as the one to undo first.
    pub run: Option<String>,
    /// How many items the undo took off the sensitive mark; digits only.
    pub lowered: Option<String>,
}

/// The run page's route: `GET /log/{run}`. It lives in `protected` like
/// every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/log/{run}", get(run_page))
}

/// `GET /log/{run}`: one run's changes in order, the undo buttons and the
/// flash line of the last undo (`?done=`). A `run` that is not a uuid, or a
/// run with no changes, is the plain 404; a store failure is the plain 500
/// ([`internal_error`]).
pub async fn run_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(run): Path<String>,
    Query(params): Query<RunQuery>,
) -> Response {
    let run = match RunId::from_str(&run) {
        Ok(run) => run,
        Err(_) => return not_found(),
    };
    let records = match state.deps.store.run_changes(run).await {
        Ok(records) => records,
        Err(error) => return internal_error("log run", &error),
    };
    if records.is_empty() {
        return not_found();
    }
    // Every item the page names, in one read; the rows look their titles up
    // here, never one query per row. The reason rule reads the items a row's
    // op names too ([`sens::named_ids`]), so they join the same read.
    let mut ids: Vec<ItemId> = Vec::new();
    for record in &records {
        ids.extend(record.item);
        ids.extend(sens::named_ids(&record.op, record.before.as_ref()));
    }
    let items = match state.deps.store.items_by_id(&ids).await {
        Ok(items) => items,
        Err(error) => return internal_error("log run", &error),
    };
    let by_id: HashMap<ItemId, &Item> = items.iter().map(|item| (item.id, item)).collect();
    // The collections the rows name: one `collections` read for the page,
    // made only when a collection row is there — those rows' reason and details
    // follow the collection's current level, and one that is gone hides them.
    let collections = if records.iter().any(sens::is_collection_row) {
        match state.deps.store.collections().await {
            Ok(collections) => collections,
            Err(error) => return internal_error("log run", &error),
        }
    } else {
        Vec::new()
    };
    let by_collection: HashMap<CollectionId, &Collection> = collections
        .iter()
        .map(|(collection, _)| (collection.id, collection))
        .collect();
    // The pages the rows name: a page row's line reads the
    // page's question, so one read per page id the run names — made only
    // when a page row is there.
    let mut page_ids: Vec<PageId> = Vec::new();
    for record in &records {
        if let Some(page) = record.page.filter(|page| !page_ids.contains(page)) {
            page_ids.push(page);
        }
    }
    let mut page_map: HashMap<PageId, KnowledgePage> = HashMap::new();
    for page in &page_ids {
        match state.deps.store.page(*page).await {
            Ok(Some(page)) => {
                page_map.insert(page.id, page);
            }
            Ok(None) => {}
            Err(error) => return internal_error("log run", &error),
        }
    }
    let by_page: HashMap<PageId, &KnowledgePage> =
        page_map.iter().map(|(id, page)| (*id, page)).collect();
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, &format!("/log/{run}"));
    let row_ctx = rows::RowContext {
        by_id: &by_id,
        by_collection: &by_collection,
        by_page: &by_page,
        current: &current,
        now,
        tz: &tz,
        run,
    };
    // The four checks per row, one computation: the rows, the reveal
    // line and the "From: " rule all read them.
    let flags: Vec<rows::RowFlags> = records
        .iter()
        .map(|record| rows::flags(record, &row_ctx))
        .collect();
    let first = &records[0];
    // The heading's title follows the log list's rule: the first
    // changed item's present title when its row may be shown, and no trace
    // when it may not — the next row is not tried. the row's
    // whole check reads — a normal item put into a sensitive collection hides
    // the row, and the heading keeps no trace of it.
    let heading_title = records
        .iter()
        .zip(&flags)
        .find(|(record, _)| record.item.is_some())
        .and_then(|(record, flags)| {
            if flags.hides_the_row() {
                return None;
            }
            let item = record.item.and_then(|id| by_id.get(&id).copied())?;
            Some(fmt::cut(&item.title, TITLE_CHARS))
        });
    // "From: " only when the capture may be shown and no row of the run is
    // hidden by any of the four checks: the message can name anything
    // a row names, so one hidden row hides the message with it.
    let from_message = if flags.iter().any(|flags| flags.hides_anything()) {
        None
    } else {
        match first.capture {
            None => None,
            Some(capture) => match state.deps.store.capture(capture).await {
                Ok(Some(capture)) if sens::shown(&current, capture.input.sensitivity) => {
                    Some(fmt::cut(&capture.input.raw_text, heading::MESSAGE_CHARS))
                }
                Ok(_) => None,
                Err(error) => return internal_error("log run", &error),
            },
        }
    };
    let left = records
        .iter()
        .filter(|record| record.undone_at.is_none())
        .count();
    // The whole-run undo stands on the heading's row with its count: not shown when one change is left — the row carries its own
    // undo — or when all are undone. It needs the fresh step-up like today.
    let undo_all = (left >= 2).then(|| {
        html! {
            form method="post" action=(format!("/log/{run}/undo")) class="run-undo" {
                input type="hidden" name="csrf" value=(current.view.csrf_token);
                button type="submit" class="btn btn-secondary" {
                    (format!("Undo all {left} changes"))
                }
            }
        }
    });
    let body = html! {
        (heading::heading(
            first.run_kind,
            heading_title.as_deref(),
            first.at,
            now,
            &tz,
            from_message.as_deref(),
            undo_all.as_ref(),
        ))
        (flash(params.done.as_deref(), params.run.as_deref(), params.lowered.as_deref()))
        @if !current.view.show_sensitive && flags.iter().any(|flags| flags.hides_the_row()) {
            (heading::reveal(&current, run))
        }
        // 1: the list wears its own class, so the wide table's
        // width rules reach this table and no other.
        div class="run-list" {
            (list("Changes", &cols(), rows::rows(&records, &row_ctx)))
        }
    };
    layout::page(&ctx, "Log run", Some(Nav::Log), body).into_response()
}

/// The list's columns: `What | State | Undo` — the row's text
/// gets a column of its own, so `#`, `About` and `Why` are gone: the sentence,
/// the field lines, the reason and the closed details stack inside What.
fn cols() -> Vec<Col> {
    vec![
        Col::new("What", Role::Title),
        Col::new("State", Role::Status),
        Col::new("Undo", Role::Actions),
    ]
}

/// The flash line after an undo redirected back with `?done=`: digits read as
/// the row count, `already` and `changed` as their fixed sentences;
/// anything else is ignored. A `changed` with a `run` that parses as a
/// [`RunId`] links that run; `&lowered=` adds the engine's fixed
/// sentence, and only the word `unknown` or ASCII digits are read.
/// The text is built from fixed strings, never from the query value.
fn flash(done: Option<&str>, run: Option<&str>, lowered: Option<&str>) -> Markup {
    let lowered = lowered
        .and_then(letopis_engine::undo::parse_lowered)
        .unwrap_or(Lowered::Count(0));
    match done {
        // the kind comes from what the value means —
        // an undo that happened, a note that nothing happened, a warning that
        // newer work stands.
        Some("already") => Message::new(
            Kind::Note,
            html! { "That was already undone." (letopis_engine::undo::lowered(lowered)) },
        )
        .render(),
        Some("changed") => match run.and_then(|value| RunId::from_str(value).ok()) {
            Some(blocking) => {
                let (before, link, after) = letopis_engine::undo::refusal_words();
                Message::new(
                    Kind::Warn,
                    html! {
                        (before)
                        a href=(format!("/log/{blocking}")) { (link) }
                        (after)
                    },
                )
                .render()
            }
            None => {
                // the engine's constant — the one sentence when nothing
                // newer stands on the item.
                Message::new(Kind::Warn, html! { (letopis_engine::undo::CHANGED) }).render()
            }
        },
        Some(value) => match value.parse::<u32>() {
            Ok(count) => Message::new(
                Kind::Ok,
                html! {
                    // the count reads in words — "1 change
                    // undone.", "3 changes undone.".
                    (fmt::plural(
                        u64::from(count),
                        "1 change undone.",
                        &format!("{count} changes undone.")
                    ))
                    (letopis_engine::undo::lowered(lowered))
                },
            )
            .render(),
            Err(_) => Markup::default(),
        },
        None => Markup::default(),
    }
}

/// The plain 404: a run that is not a uuid, or one with no changes.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}
