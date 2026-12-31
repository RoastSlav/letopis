//! The run page's rows: one row per change — the change's sentence
//! ([`labels::run_word`]: "Created a task", "Changed the due date and the
//! topics", "Undid a change"), the item's title as its link, up to three
//! changed-field lines ("Due: 2026-12-08 10:00 → 2026-12-11 10:00") for an
//! update whose reason shows, the muted reason and the closed "Raw details". A
//! hidden row reads "A sensitive change" and keeps its undo. The four sensitivity
//! checks live in [`flags`], one computation per row.

use std::collections::HashMap;

use jiff::{Timestamp, tz::TimeZone};
use letopis_core::change::ChangeRecord;
use letopis_core::collection::Collection;
use letopis_core::ids::{CollectionId, ItemId, PageId, RunId};
use letopis_core::item::Item;
use letopis_core::pages::KnowledgePage;
use maud::{Markup, html};
use serde_json::Value;

use crate::fmt;
use crate::labels;
use crate::pages::json_view::json_leaves;
use crate::pages::sens::{self, HIDDEN};
use crate::session_mw::Current;

use super::TITLE_CHARS;

/// The reason characters the row's reason line shows.
const REASON_CHARS: usize = 300;

/// The detail lines a `<details>` shows before `… N more`.
const DETAIL_LINES: usize = 60;

/// What a hidden row reads in place of its sentence.
const SENSITIVE_CHANGE: &str = "A sensitive change";

/// What every row of the page reads: the batched reads, the session's view
/// and the run's id for the undo forms.
pub(super) struct RowContext<'a> {
    /// The items the page's batched read returned.
    pub by_id: &'a HashMap<ItemId, &'a Item>,
    /// The collections the page's batched read returned.
    pub by_collection: &'a HashMap<CollectionId, &'a Collection>,
    /// The pages the page's reads returned.
    pub by_page: &'a HashMap<PageId, &'a KnowledgePage>,
    /// The session's view: the switch and its tokens.
    pub current: &'a Current,
    /// The clock's now, for the undone times.
    pub now: Timestamp,
    /// The user's zone.
    pub tz: &'a TimeZone,
    /// The run the rows belong to.
    pub run: RunId,
}

/// What the sensitivity rules say about one row: the four checks of
/// [`flags`], read once per row by the row, the reveal line and the message.
pub(super) struct RowFlags {
    /// The item's level or a JSON mark hides the row itself.
    pub hidden: bool,
    /// A page row whose scope or citation the session does not show, or whose
    /// page is sensitive now (1).
    pub page_hidden: bool,
    /// A collection row whose collection the session does not show, or gone.
    pub collection_hidden: bool,
    /// The reason hides: it can name a title the session may not see.
    pub reason_hidden: bool,
}

impl RowFlags {
    /// Whether the row's own words hide — the row reads "A sensitive change".
    pub(super) fn hides_the_row(&self) -> bool {
        self.hidden || self.page_hidden || self.collection_hidden
    }

    /// Whether anything of the row hides — the four checks the run's "From: "
    /// rule reads: one such row hides the message with it. It is the reason
    /// check's own condition: the three row checks and the reason's.
    pub(super) fn hides_anything(&self) -> bool {
        self.reason_hidden
    }
}

/// The four checks for one row: hidden when the session may
/// not see the item's level, or when the JSON marks the row and the switch is
/// off ([`sens::row_shown`]); a page row hides when the item its scope or a
/// block cites the session does not show ([`sens::page_shown`]) or the page
/// itself is sensitive now (1, [`page_now_hidden`]); a collection
/// row hides when the collection's current level the session does not show
/// ([`sens::collection_shown`]); the reason hides when it can name a title the
/// session may not see ([`sens::reason_shown`]).
pub(super) fn flags(record: &ChangeRecord, ctx: &RowContext<'_>) -> RowFlags {
    let item = record.item.and_then(|id| ctx.by_id.get(&id).copied());
    let hidden = !sens::row_shown(ctx.current, record, item);
    let page_hidden =
        !sens::page_shown(ctx.current, record, ctx.by_id) || page_now_hidden(record, ctx);
    let collection_hidden = !sens::collection_shown(ctx.current, record, ctx.by_collection);
    let reason_hidden = hidden
        || page_hidden
        || collection_hidden
        || !sens::reason_shown(ctx.current, record, ctx.by_id);
    RowFlags {
        hidden,
        page_hidden,
        collection_hidden,
        reason_hidden,
    }
}

/// Whether the page the row names is sensitive now (1): the
/// page's own current level hides the row like a sensitive item's does —
/// [`sens::page_shown`] reads only what the old op and its image cite, never
/// the page's level today. A page that no longer exists reads nothing here:
/// the op and the image decide, as today.
fn page_now_hidden(record: &ChangeRecord, ctx: &RowContext<'_>) -> bool {
    match record.page.and_then(|page| ctx.by_page.get(&page).copied()) {
        Some(page) => !sens::shown(ctx.current, page.sensitivity),
        None => false,
    }
}

/// The run page's rows: one row per change, in the run's order.
pub(super) fn rows(records: &[ChangeRecord], ctx: &RowContext<'_>) -> Vec<Vec<Markup>> {
    records.iter().map(|record| row(record, ctx)).collect()
}

/// One change row's cells: three — **What**, **State** and
/// **Undo**. What stacks the sentence with the item's title as its link
/// (weight 600, phone too), the changed-field lines, the muted reason and the
/// closed "Raw details". A hidden row reads "A sensitive change" and keeps its
/// undo: undoing reveals nothing.
fn row(record: &ChangeRecord, ctx: &RowContext<'_>) -> Vec<Markup> {
    let flags = flags(record, ctx);
    let op_json = serde_json::to_value(&record.op).unwrap_or_default();
    let item = record.item.and_then(|id| ctx.by_id.get(&id).copied());
    let word = if flags.hides_the_row() {
        SENSITIVE_CHANGE.to_string()
    } else {
        labels::run_word(record)
    };
    let field_lines = if flags.reason_hidden {
        Vec::new()
    } else {
        super::fields::field_lines(record, ctx)
    };
    let reason = if flags.reason_hidden {
        html! { (HIDDEN) }
    } else {
        html! { (fmt::cut(record.op.reason(), REASON_CHARS)) }
    };
    vec![
        html! {
            span class="run-what-line" {
                (word)
                @if !flags.hides_the_row() {
                    @if let Some(title) = about(record, item, ctx) {
                        " · " (title)
                    }
                }
            }
            @if !field_lines.is_empty() {
                ul class="field-lines" {
                    @for line in &field_lines {
                        li { (line) }
                    }
                }
            }
            p class="muted run-what-reason" { (reason) }
            (details(record, &op_json, flags.hides_the_row()))
        },
        html! {
            @if let Some(at) = record.undone_at {
                "Undone " (fmt::date_cell(at, ctx.now, ctx.tz))
            }
        },
        html! {
            @if record.undone_at.is_none() {
                form method="post"
                    action=(format!("/log/change/{}/undo", record.id))
                    class="row-undo" {
                    input type="hidden" name="csrf" value=(ctx.current.view.csrf_token);
                    input type="hidden" name="run" value=(ctx.run);
                    button type="submit" class="btn btn-small btn-secondary" { "Undo" }
                }
            }
        },
    ]
}

/// The words after the sentence: the item's current title as
/// its link, a collection by its name and a page by its question — each
/// filtered by its own level ([`sens::shown`]), else "a collection" / "a
/// page"; `None` for a row that names nothing. No id stands in the text.
/// Hidden rows never reach here.
fn about(record: &ChangeRecord, item: Option<&Item>, ctx: &RowContext<'_>) -> Option<Markup> {
    if let Some(item) = item {
        return Some(html! {
            a href=(format!("/items/{}", item.id)) { (fmt::cut(&item.title, TITLE_CHARS)) }
        });
    }
    if let Some(collection) = record.collection {
        let name = ctx
            .by_collection
            .get(&collection)
            .filter(|collection| sens::shown(ctx.current, collection.sensitivity))
            .map(|collection| fmt::cut(&collection.name, TITLE_CHARS));
        return Some(html! { (name.unwrap_or_else(|| "a collection".to_string())) });
    }
    if let Some(page) = record.page {
        let question = ctx
            .by_page
            .get(&page)
            .filter(|page| sens::shown(ctx.current, page.sensitivity))
            .map(|page| fmt::cut(&page.question, TITLE_CHARS));
        return Some(html! { (question.unwrap_or_else(|| "a page".to_string())) });
    }
    None
}

/// The row's `<details>`: the op JSON's leaves (the `op` and `reason` keys
/// left out) and the before-image JSON's leaves, at most [`DETAIL_LINES`],
/// then `… N more`. A hidden row shows the marker alone; the closed part reads
/// like a page's sources: `--t-sm`, muted summary.
fn details(record: &ChangeRecord, op_json: &Value, hidden: bool) -> Markup {
    if hidden {
        return html! {
            details class="run-raw" {
                summary { "Raw details" }
                ul { li { (HIDDEN) } }
            }
        };
    }
    let (lines, more) = detail_lines(record, op_json);
    html! {
        details class="run-raw" {
            summary { "Raw details" }
            ul {
                @for line in &lines {
                    li { (line) }
                }
            }
            @if more > 0 {
                p { "… " (more) " more" }
            }
        }
    }
}

/// The detail lines of one record: the op's leaves with `op` and `reason` out,
/// then the before-image's leaves, filling [`DETAIL_LINES`] between them.
fn detail_lines(record: &ChangeRecord, op_json: &Value) -> (Vec<String>, usize) {
    let mut op = op_json.clone();
    if let Some(map) = op.as_object_mut() {
        map.remove("op");
        map.remove("reason");
    }
    let (mut lines, mut more) = json_leaves(&op, DETAIL_LINES);
    if let Some(before) = &record.before {
        let room = DETAIL_LINES - lines.len();
        let (before_lines, before_more) = json_leaves(before, room);
        lines.extend(before_lines);
        more += before_more;
    }
    (lines, more)
}
