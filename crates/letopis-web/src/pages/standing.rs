//! The standing pages: `GET /pages` — the list of the pages Letopis
//! writes about the user's life — and `GET /pages/{id}`, one page in full. The
//! `me` page comes first when it is there, the rest in the store's order (newest
//! update first). The list reads `Question | Status | About | Updated`:
//! the question links to the page, the status holds the `Archived` tag, About
//! names what the page is about — the person's or project's title from one
//! batched [`items_by_id`](letopis_core::ports::ItemRead::items_by_id) call, the
//! topic, the waiting value — and Updated is the user's local time or
//! `Not yet`. A `Sensitive` page with the session's toggle off shows only the
//! words "A sensitive page" in the list and the shared hidden-page notice on
//! its page; `?archived=1` includes the archived ones and marks them.

use std::collections::HashMap;
use std::str::FromStr;

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::Path;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::{Item, ItemStatus};
use letopis_core::pages::{ArchiveBy, KnowledgePage, PageBlock, PageScope};
use maud::{Markup, html};
use serde::Deserialize;

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list};
use crate::pages::internal_error;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;

/// The list's `?archived=`: exactly `1` includes the archived pages (a bare
/// checkbox submits `on`; the server reads exactly `1`).
#[derive(Deserialize)]
struct PagesQuery {
    /// Exactly `1` includes archived pages.
    archived: Option<String>,
}

/// The pages' routes: `GET /pages` (the list) and `GET /pages/{id}` (one page).
/// They live in `protected` like every page.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/pages", get(standing_page))
        .route("/pages/{id}", get(page_view))
}

/// `GET /pages?archived=`: the list of the pages, the `me` page first. A store
/// failure is the plain 500 ([`internal_error`]).
async fn standing_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<PagesQuery>,
) -> Response {
    let include_archived = params.archived.as_deref() == Some("1");
    let pages = match state.deps.store.list_pages(include_archived).await {
        Ok(pages) => pages,
        Err(error) => return internal_error("pages", &error),
    };
    // an empty list without the archived ones reads once
    // with them — archived pages exist, so the sentence says "No live pages."
    // and offers the filter, never "No pages yet.".
    let archived_only = pages.is_empty()
        && !include_archived
        && match state.deps.store.list_pages(true).await {
            Ok(all) => !all.is_empty(),
            Err(error) => return internal_error("pages", &error),
        };
    // the About cell names the person or project of a scope — one
    // batched read for the whole list, never one query per page. A person or
    // project the session does not show or the store has left stands empty.
    let scope_ids: Vec<ItemId> = pages
        .iter()
        .filter_map(|page| match &page.scope {
            PageScope::Person { item } | PageScope::Project { item } => Some(*item),
            _ => None,
        })
        .collect();
    let scope_items = match state.deps.store.items_by_id(&scope_ids).await {
        Ok(items) => items,
        Err(error) => return internal_error("pages", &error),
    };
    let by_id: HashMap<ItemId, &Item> = scope_items.iter().map(|item| (item.id, item)).collect();
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(
        &current,
        now,
        uri.path_and_query().map_or("/pages", |pq| pq.as_str()),
    );
    let body = html! {
        h1 { "Pages" }
        (archived_form(include_archived))
        @if pages.is_empty() {
            @if archived_only {
                (crate::list::empty(
                    "No live pages.",
                    "",
                    Some(("Include archived ones", "/pages?archived=1")),
                ))
            } @else {
                (crate::list::empty(
                    "No pages yet.",
                    "Letopis proposes one when enough items belong together.",
                    None,
                ))
            }
        } @else {
            (page_table(&pages, &current, now, &tz, &by_id))
        }
    };
    layout::page(&ctx, "Pages", Some(Nav::Pages), body).into_response()
}

/// The archive filter (GET, no CSRF): the `archived` checkbox (`value="1"`, the
/// words "Include archived ones" the empty-state link uses too) and the submit,
/// in the reusable `form.filters` row.
fn archived_form(include: bool) -> Markup {
    html! {
        form method="get" action="/pages" class="filters" {
            label {
                input type="checkbox" name="archived" value="1" checked[include];
                "Include archived ones"
            }
            button type="submit" class="btn btn-secondary" { "Filter" }
        }
    }
}

/// The pages in the order the list shows them: the `me` page first when
/// present, the rest in the store's order.
fn ordered(pages: &[KnowledgePage]) -> Vec<&KnowledgePage> {
    let mut out: Vec<&KnowledgePage> = pages
        .iter()
        .filter(|page| matches!(page.scope, PageScope::Me))
        .collect();
    out.extend(
        pages
            .iter()
            .filter(|page| !matches!(page.scope, PageScope::Me)),
    );
    out
}

/// The list table (through the one list component): `Question | Status
/// | About | Updated`. The question links to the page; the status holds the
/// `Archived` tag on an archived page; About is the scope's words from
/// [`labels::page_about`] and, on a person or project scope, the item's title
/// as a link from the one batched read; Updated is [`fmt::date_cell`] or
/// `Not yet`. A sensitive page the session does not show keeps the row with
/// the words "A sensitive page", no link, no tags and an empty About.
fn page_table(
    pages: &[KnowledgePage],
    current: &Current,
    now: Timestamp,
    tz: &TimeZone,
    by_id: &HashMap<ItemId, &Item>,
) -> Markup {
    let cols = [
        Col::new("Question", Role::Title),
        Col::new("Status", Role::Status),
        Col::new("About", Role::Text),
        Col::new("Updated", Role::Date),
    ];
    let rows: Vec<Vec<Markup>> = ordered(pages)
        .iter()
        .map(|page| {
            vec![
                question_cell(page, current),
                status_cell(page, current),
                about_cell(page, by_id, current),
                updated_cell(page, now, tz),
            ]
        })
        .collect();
    list("Pages", &cols, rows)
}

/// The question cell's content: the link to the page, or the hidden page's
/// words — "A sensitive page", the words of the other hidden things — with no
/// link when the session does not show the page.
fn question_cell(page: &KnowledgePage, current: &Current) -> Markup {
    if !sens::shown(current, page.sensitivity) {
        return html! { "A sensitive page" };
    }
    html! {
        a href=(page_href(page)) { (page.question) }
    }
}

/// The status cell's content: the `Archived` tag on an archived page, nothing
/// on a live one — and nothing on a hidden page, which carries no marks.
fn status_cell(page: &KnowledgePage, current: &Current) -> Markup {
    if !page.archived || !sens::shown(current, page.sensitivity) {
        return Markup::default();
    }
    html! {
        span class="tag" { "Archived" }
    }
}

/// The About cell's content: the scope's own words from [`labels::page_about`],
/// and on a person or project scope the item's title as a link — empty when
/// the item is gone or the session does not show it, and empty on a hidden
/// page, which names no scope.
fn about_cell(page: &KnowledgePage, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    if !sens::shown(current, page.sensitivity) {
        return Markup::default();
    }
    match labels::page_about(&page.scope) {
        Some(text) => html! { (text) },
        None => scope_item_link(&page.scope, by_id, current),
    }
}

/// The person or project a scope names as a link with its title: empty when
/// the batched read has no such item, it is removed, or the session does not
/// show its level.
fn scope_item_link(scope: &PageScope, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    let id = match scope {
        PageScope::Person { item } | PageScope::Project { item } => *item,
        _ => return Markup::default(),
    };
    match by_id.get(&id) {
        Some(item)
            if item.status != ItemStatus::Removed && sens::shown(current, item.sensitivity) =>
        {
            html! { a href=(format!("/items/{id}")) { (item.title) } }
        }
        _ => Markup::default(),
    }
}

/// The Updated cell's content: the user's local time, or `Not yet` before
/// the first build.
fn updated_cell(page: &KnowledgePage, now: Timestamp, tz: &TimeZone) -> Markup {
    match page.refreshed_at {
        Some(at) => fmt::date_cell(at, now, tz),
        None => html! { "Not yet" },
    }
}

/// The page's href: `/pages/{id}`.
fn page_href(page: &KnowledgePage) -> String {
    format!("/pages/{}", page.id)
}

/// `GET /pages/{id}`: one page in full — its question, its version line, its
/// sections with their blocks and their cited items. A non-uuid or unknown id is
/// the plain 404; a store failure is the plain 500 ([`internal_error`]). A
/// sensitive page the session does not show renders the notice alone.
async fn page_view(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
) -> Response {
    let id = match PageId::from_str(&raw) {
        Ok(id) => id,
        Err(_) => return not_found(),
    };
    let page = match state.deps.store.page(id).await {
        Ok(Some(page)) => page,
        Ok(None) => return not_found(),
        Err(error) => return internal_error("page", &error),
    };
    if !sens::shown(&current, page.sensitivity) {
        return notice(&current, state.deps.clock.now(), &page);
    }
    // The one batched title read for every item the page cites: a constant
    // number of port calls, never one query per block.
    let cited = match state.deps.store.items_by_id(&page.cited_items()).await {
        Ok(items) => items,
        Err(error) => return internal_error("page", &error),
    };
    let by_id: HashMap<ItemId, &Item> = cited.iter().map(|item| (item.id, item)).collect();
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, &format!("/pages/{id}"));
    let body = html! {
        h1 { (page.question) }
        (header_line(&page, now, &tz))
        @if page.block_count() == 0 {
            @if page.archived {
                (crate::list::empty("This page is archived and empty.", "", None))
            } @else {
                (crate::list::empty(
                    "Nothing on this page yet.",
                    "It fills when items about it are saved.",
                    None,
                ))
            }
        } @else {
            (sections(&page, &by_id, &current))
        }
        @if page.refreshed_at.is_some() {
            (version_line(&page))
        }
    };
    layout::page(&ctx, "Page", Some(Nav::Pages), body).into_response()
}

/// The notice a sensitive page shows with the toggle off: the shared hidden-page shell ([`super::sensitive_notice`]) — the
/// heading "A sensitive page" and the button that turns the switch on and
/// comes back here. No short id, no sentence: nothing of the page stands, and
/// no scope word with it.
fn notice(current: &Current, now: Timestamp, page: &KnowledgePage) -> Response {
    super::sensitive_notice(
        current,
        now,
        "A sensitive page",
        &format!("/pages/{}", page.id),
        "Page",
        Some(Nav::Pages),
        StatusCode::OK,
    )
}

/// The plain 404: a non-uuid or an unknown page.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}

/// The line under the question: when the page was updated — the
/// owner's local time, or `Not updated yet` before the first build (the list
/// keeps the shorter `Not yet`) — and, only when archived, who archived it:
/// "you" or "Letopis", an exhaustive match on [`ArchiveBy`].
fn header_line(page: &KnowledgePage, now: Timestamp, tz: &TimeZone) -> Markup {
    html! {
        p class="page-line" {
            @if let Some(at) = page.refreshed_at {
                "Updated " (fmt::date_cell(at, now, tz))
            } @else {
                "Not updated yet"
            }
            @if let Some(who) = page.archived_by {
                " · Archived by " (archived_by_word(who))
            }
        }
    }
}

/// Who archived the page, in the header line's words: the user or Letopis.
/// An exhaustive match — a new [`ArchiveBy`] variant does not compile until
/// it has its words.
fn archived_by_word(who: ArchiveBy) -> &'static str {
    match who {
        ArchiveBy::Owner => "you",
        ArchiveBy::Dream => "Letopis",
    }
}

/// The version at the muted end of the page: the number moved off the
/// line under the question, with no `title` on it. it stands only
/// once the page was updated — a page that never was shows no version at all.
fn version_line(page: &KnowledgePage) -> Markup {
    html! {
        p class="page-line" { "Version " (page.version) }
    }
}

/// The page's sections in order: each an `<h2>` and its blocks as paragraphs — no bullets.
fn sections(page: &KnowledgePage, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    html! {
        @for section in &page.sections {
            h2 { (section.name) }
            @for block in &section.blocks {
                (block_item(block, by_id, current))
            }
        }
    }
}

/// One block: its text as a pre-wrapped paragraph, the flagged tag
/// with its sentence under it when the block is flagged, and its sources
/// after it.
fn block_item(block: &PageBlock, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    html! {
        div class="block" {
            p class="pre-wrap" { (block.text) }
            @if block.flagged {
                p class="flag-line" {
                    span class="tag" { "May be out of date" }
                }
                p class="flag-why" { "An item this rests on was removed." }
            }
            (sources(block, by_id, current))
        }
    }
}

/// The block's sources: the items it
/// cites, counted — gone items count as "N removed" and stand nowhere. Any
/// hidden source beside a shown one folds the block's sources — the hidden
/// one stands inside as the marker — and so do two or more shown ones; the
/// summary counts the shown sources, "1 source" in the singular. A block
/// whose only sources are hidden says "hidden source" — never a folded part
/// counting "0 sources". One shown source with nothing hidden stands alone as
/// a small link reading "Source: <link>". Hidden sources on a shown page are
/// defensive only — the level rule makes such a page sensitive itself.
fn sources(block: &PageBlock, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    let mut inside: Vec<Markup> = Vec::new();
    let mut shown = 0usize;
    let mut hidden = 0usize;
    let mut removed = 0usize;
    for id in &block.based_on {
        match by_id.get(id) {
            Some(item)
                if item.status != ItemStatus::Removed && sens::shown(current, item.sensitivity) =>
            {
                shown += 1;
                inside.push(html! { a href=(format!("/items/{id}")) { (item.title) } });
            }
            Some(item) if item.status == ItemStatus::Removed => removed += 1,
            Some(_) => {
                hidden += 1;
                inside.push(html! { (sens::HIDDEN) });
            }
            None => removed += 1,
        }
    }
    let tail = if removed > 0 {
        format!(" · {removed} removed")
    } else {
        String::new()
    };
    if shown >= 2 || (hidden > 0 && shown >= 1) {
        html! {
            details class="sources" {
                summary { (shown) " " (fmt::plural(shown as u64, "source", "sources")) (tail) }
                @for part in inside {
                    (part) " "
                }
            }
        }
    } else if hidden > 0 {
        html! {
            p class="source-line" { "hidden source" (tail) }
        }
    } else if let Some(link) = inside.into_iter().next() {
        html! {
            p class="source-line" { "Source: " (link) (tail) }
        }
    } else if removed > 0 {
        html! {
            p class="source-line" { (removed) " removed" }
        }
    } else {
        Markup::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::testutil::current;
    use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};

    /// An item titled `title` at `sensitivity`, the field shape the rules
    /// tests build.
    fn item(title: &str, sensitivity: Sensitivity) -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Person,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Person.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Extracted,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity,
            captures: Vec::new(),
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        }
    }

    /// a Normal page over a Sensitive scope item names nobody —
    /// the About cell stays empty while the switch is off, and names the item
    /// with its link when it is on. Through the store such a page is already
    /// Sensitive, so the cell is tested here directly with the Normal
    /// page the rule would have to carry.
    #[test]
    fn a_hidden_scope_item_is_not_named() {
        let mira = item("Mira the Mechanic", Sensitivity::Sensitive);
        let by_id: HashMap<ItemId, &Item> = HashMap::from([(mira.id, &mira)]);
        let page = KnowledgePage::new_empty(
            "Who is Mira to me?".to_string(),
            PageScope::Person { item: mira.id },
            None,
            Sensitivity::Normal,
            Timestamp::UNIX_EPOCH,
        );
        let hidden = about_cell(&page, &by_id, &current(false));
        assert!(hidden.0.is_empty(), "{}", hidden.0);
        let shown = about_cell(&page, &by_id, &current(true));
        assert!(
            shown.0.contains(&format!(
                "href=\"/items/{}\">Mira the Mechanic</a>",
                mira.id
            )),
            "{}",
            shown.0
        );
    }

    /// one shown and one hidden source — the folded form
    /// stands with any hidden source, the count reads "1 source", the shown
    /// link and the hidden marker both stand inside.
    #[test]
    fn one_shown_and_one_hidden_source_fold_together() {
        let open = item("The car", Sensitivity::Normal);
        let secret = item("secret project", Sensitivity::Sensitive);
        let by_id: HashMap<ItemId, &Item> = HashMap::from([(open.id, &open), (secret.id, &secret)]);
        let block = PageBlock::new("a note", vec![open.id, secret.id]);
        let markup = sources(&block, &by_id, &current(false)).into_string();
        assert!(markup.contains("<details class=\"sources\">"), "{markup}");
        assert!(markup.contains("<summary>1 source</summary>"), "{markup}");
        assert!(
            markup.contains(&format!("href=\"/items/{}\">The car</a>", open.id)),
            "{markup}"
        );
        assert!(markup.contains("[sensitive — hidden]"), "{markup}");
    }

    /// a block whose only sources are hidden says
    /// "hidden source" — never a folded part counting "0 sources".
    #[test]
    fn a_block_with_only_hidden_sources_says_hidden_source() {
        let secret = item("secret project", Sensitivity::Sensitive);
        let by_id: HashMap<ItemId, &Item> = HashMap::from([(secret.id, &secret)]);
        let block = PageBlock::new("a note", vec![secret.id]);
        let markup = sources(&block, &by_id, &current(false)).into_string();
        assert!(markup.contains("hidden source"), "{markup}");
        assert!(!markup.contains("0 sources"), "{markup}");
        assert!(!markup.contains("<details"), "{markup}");
    }
}
