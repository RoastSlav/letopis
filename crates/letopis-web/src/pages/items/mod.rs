//! The items list: `GET /items` — a filtered, paged list of
//! items, newest update first, and the `q` field over the store's text search.
//! The filter form (search, kind, topic, closed) is a GET with no CSRF; the
//! paging links keep every filter. The rows live in [`rows`].

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::Query;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity, Topic};
use letopis_core::ports::{ItemQuery, SearchQuery};
use maud::{Markup, html};
use serde::Deserialize;

use crate::errors;
use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::pages::internal_error;
use crate::pages::items::rows::item_table;
use crate::session_mw::Current;
use crate::state::WebState;

mod rows;

/// The page size: the query asks for one item more than this to know whether a
/// next page exists; the extra one is never shown.
const PAGE_SIZE: u32 = 50;

/// The most topics the dropdown lists, most used first.
const MAX_TOPICS: usize = 100;

/// The most `?offset=` may ask for; garbage reads as 0.
const MAX_OFFSET: u32 = 100_000;

/// The `?kind=`, `?topic=`, `?closed=`, `?q=` and `?offset=` of the list, as
/// plain text: an unparseable kind or topic is the 400 of its own, a garbage
/// offset reads as 0, and a `q` blank after trimming is the plain list.
#[derive(Deserialize)]
struct ItemsQuery {
    /// The kind filter's name; absent or empty means every kind.
    kind: Option<String>,
    /// The topic filter's slug; absent or empty means every topic.
    topic: Option<String>,
    /// Exactly `1` includes finished and removed items; anything else leaves them out.
    closed: Option<String>,
    /// The search words; absent, empty or blank means the plain list.
    q: Option<String>,
    /// How many items to skip before the page; garbage reads as 0.
    offset: Option<String>,
}

/// The list's route: `GET /items`. It lives in `protected` like every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/items", get(items_page))
}

/// `GET /items?kind=&topic=&closed=&q=&offset=`: the list, newest update first,
/// [`PAGE_SIZE`] per page — or, with `q`, the search's best matches.
/// A `kind` [`ItemKind::parse`] does not know is `400` `Unknown kind.`, a
/// `topic` [`Topic::parse`] refuses is `400` `Bad topic.`, and a store failure
/// is the plain 500 ([`internal_error`]).
async fn items_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<ItemsQuery>,
) -> Response {
    let kind = match non_empty(params.kind.as_deref()) {
        None => None,
        Some(name) => match ItemKind::parse(name) {
            Ok(kind) => Some(kind),
            Err(_) => return errors::Refusal::new("Unknown kind.").into_response(),
        },
    };
    let topic = match non_empty(params.topic.as_deref()) {
        None => None,
        Some(slug) => match Topic::parse(slug) {
            Ok(topic) => Some(topic),
            Err(_) => return errors::Refusal::new("Bad topic.").into_response(),
        },
    };
    let closed = params.closed.as_deref() == Some("1");
    let offset = params
        .offset
        .as_deref()
        .and_then(|offset| offset.parse().ok())
        .unwrap_or(0)
        .min(MAX_OFFSET);
    // `q` blank after trimming is the plain list; a `q` with no search
    // words matches nothing — the store answers both the same way.
    let query_text = params
        .q
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let searching = query_text.is_some();
    let shown: Vec<Item> = match &query_text {
        Some(text) => match search_items(
            &state,
            text,
            kind.into_iter().collect(),
            topic.clone(),
            closed,
            current.view.show_sensitive,
        )
        .await
        {
            Ok(items) => items,
            Err(error) => return internal_error("items", &error),
        },
        None => match state
            .deps
            .store
            .list_items(&ItemQuery {
                kinds: kind.into_iter().collect(),
                topic: topic.clone(),
                include_closed: closed,
                // the removed ones are left out always, even with the
                // finished ones included — before the limit, like the port says.
                without_removed: true,
                // with a topic filter and the switch off the hidden rows
                // under `?topic=health` tell that such items exist — the read
                // takes the normal items only, so none stands.
                sensitivity: (topic.is_some() && !current.view.show_sensitive)
                    .then_some(Sensitivity::Normal),
                offset,
                limit: PAGE_SIZE + 1,
                ..Default::default()
            })
            .await
        {
            Ok(items) => items,
            Err(error) => return internal_error("items", &error),
        },
    };
    let topics = match state
        .deps
        .store
        .topics_visible(current.view.show_sensitive)
        .await
    {
        Ok(topics) => topics,
        Err(error) => return internal_error("items", &error),
    };
    // The search has no paging: its best matches stand as they come, at most
    // [`PAGE_SIZE`] of them.
    let (shown, next) = if searching {
        (shown, false)
    } else {
        let next = shown.len() > PAGE_SIZE as usize;
        (shown.into_iter().take(PAGE_SIZE as usize).collect(), next)
    };
    // the second read — only when the first is empty and
    // no filter narrows it — tells "nothing at all" from "nothing open": a read
    // with `include_closed` and `limit: 1` that is empty too makes "No items
    // yet" true. it takes `without_removed` too, so a
    // store of only removed items says "No items yet." instead of leading to
    // an empty finished page. A search answers with its own sentence instead.
    let nothing_at_all = !searching
        && shown.is_empty()
        && kind.is_none()
        && topic.is_none()
        && offset == 0
        && match state
            .deps
            .store
            .list_items(&ItemQuery {
                include_closed: true,
                without_removed: true,
                limit: 1,
                ..Default::default()
            })
            .await
        {
            Ok(items) => items.is_empty(),
            Err(error) => return internal_error("items", &error),
        };
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let today = state.deps.clock.today();
    let ctx = Ctx::from_current(
        &current,
        now,
        uri.path_and_query().map_or("/items", |pq| pq.as_str()),
    );
    let body = html! {
        h1 { "Items" }
        (filters(kind, topic.as_ref(), closed, &topics, query_text.as_deref()))
        @if shown.is_empty() {
            (empty_state(kind, topic.as_ref(), closed, offset, nothing_at_all, query_text.as_deref()))
        } @else {
            (count_line(shown.len(), offset, query_text.as_deref(), kind, topic.as_ref(), closed))
            (item_table(&shown, &current, now, &tz, today))
        }
        @if !searching {
            (paging(kind, topic.as_ref(), closed, offset, next))
        }
    };
    layout::page(&ctx, "Items", Some(Nav::Items), body).into_response()
}

/// the search behind `q` — the store's text search (no embedding from a
/// page view), the same kind, topic and closed filters as the plain list, the
/// removed items never, and with the session's switch off the sensitive items
/// never: neither listed nor counted. Best match first, at most [`PAGE_SIZE`];
/// the hits are read back by id, which keeps the order asked.
async fn search_items(
    state: &WebState,
    text: &str,
    kinds: Vec<ItemKind>,
    topic: Option<Topic>,
    closed: bool,
    show_sensitive: bool,
) -> Result<Vec<Item>, StoreError> {
    let hits = state
        .deps
        .store
        .search_items(&SearchQuery {
            text: text.to_string(),
            kinds,
            topic,
            include_closed: closed,
            without_removed: true,
            normal_only: !show_sensitive,
            limit: PAGE_SIZE,
            ..Default::default()
        })
        .await?;
    let ids: Vec<ItemId> = hits.into_iter().map(|hit| hit.item).collect();
    state.deps.store.items_by_id(&ids).await
}

/// The empty state of the list: a search without a hit
/// says what was searched for and offers "Clear"; "No items yet." only
/// when no filter narrows the list and even the finished items are none; an
/// offset past the end says "No more items."; the finished ones already
/// included say "No items match."; otherwise the open items do not match and
/// the finished ones are the way in.
fn empty_state(
    kind: Option<ItemKind>,
    topic: Option<&Topic>,
    closed: bool,
    offset: u32,
    nothing_at_all: bool,
    query: Option<&str>,
) -> Markup {
    if let Some(query) = query {
        return crate::list::empty(
            &format!("Nothing found for “{query}”."),
            "",
            Some(("Clear", "/items")),
        );
    }
    if nothing_at_all {
        return crate::list::empty(
            "No items yet.",
            "Send Letopis a message and it files what matters here.",
            Some(("Chat", "/chat")),
        );
    }
    if offset > 0 {
        return crate::list::empty(
            "No more items.",
            "",
            Some(("Back to the first ones", &href(kind, topic, closed, 0))),
        );
    }
    if closed {
        // The finished ones are in the scan already, so "Show all" keeps them
        // in: a bare `/items` would drop the finished
        // ones and show less than "all".
        return crate::list::empty("No items match.", "", Some(("Show all", "/items?closed=1")));
    }
    crate::list::empty(
        "No open items match.",
        "",
        Some(("Include finished ones", &href(kind, topic, true, 0))),
    )
}

/// The parameter's value when it carries one: absent and empty both mean none.
fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// The filter form (GET, no CSRF): the search field first (`type="search"`,
/// name `q`, its own full-width line), then the kind select (`All` plus every
/// [`ItemKind::ALL`] name, from the enum), the topic select (`All`
/// plus the visible topics, first [`MAX_TOPICS`]), the `closed` checkbox
/// (`value="1"`: a bare checkbox submits `on`, and the server reads exactly
/// `1`) and the submit. The query stands in the field escaped, and nowhere
/// else on the page but the count line.
fn filters(
    kind: Option<ItemKind>,
    topic: Option<&Topic>,
    closed: bool,
    topics: &[(Topic, u32)],
    query: Option<&str>,
) -> Markup {
    html! {
        form method="get" action="/items" class="filters" {
            label class="filters-search" {
                "Search"
                input type="search" name="q" value=(query.unwrap_or(""));
            }
            label {
                "Kind"
                select name="kind" {
                    option value="" selected[kind.is_none()] { "All" }
                    @for entry in ItemKind::ALL {
                        option value=(entry.as_str()) selected[kind == Some(entry)] {
                            (labels::item_kind(entry))
                        }
                    }
                }
            }
            label {
                "Topic"
                select name="topic" {
                    option value="" selected[topic.is_none()] { "All" }
                    @for (entry, _count) in topics.iter().take(MAX_TOPICS) {
                        option value=(entry.as_str()) selected[topic == Some(entry)] {
                            (entry.as_str())
                        }
                    }
                }
            }
            label {
                input type="checkbox" name="closed" value="1" checked[closed];
                "Include finished ones"
            }
            button type="submit" class="btn btn-secondary" { "Filter" }
        }
    }
}

/// The line above the list: the rows on this page,
/// naming the filter. A later page (`offset > 0`) says the rows it holds —
/// "Items 51 to 53", or "Item 51" for its one row; the first page
/// with more pages says the page's size — "50 newest items"; the rest counts
/// the rows. A topic filter is named in every plain form ("50 newest items
/// about kitchen"). The search's matches name what was searched for, or say
/// the best matches when the page is full. Never a total. The active filters
/// get one "Clear" link.
fn count_line(
    shown: usize,
    offset: u32,
    query: Option<&str>,
    kind: Option<ItemKind>,
    topic: Option<&Topic>,
    closed: bool,
) -> Markup {
    let sentence = match query {
        Some(_) if shown >= PAGE_SIZE as usize => "Showing the 50 best matches".to_string(),
        Some(query) => format!(
            "{} {} for “{}”",
            shown,
            fmt::plural(shown as u64, "match", "matches"),
            query
        ),
        None if offset > 0 => {
            // one row on a later page says "Item 51", not
            // "Items 51 to 51".
            if shown == 1 {
                format!("Item {}", offset + 1)
            } else {
                format!(
                    "Items {} to {}",
                    offset + 1,
                    offset.saturating_add(shown as u32)
                )
            }
        }
        None if shown >= PAGE_SIZE as usize => "50 newest items".to_string(),
        None => format!("{} {}", shown, fmt::plural(shown as u64, "item", "items")),
    };
    let sentence = match (query.is_none(), topic) {
        (true, Some(topic)) => format!("{sentence} about {}", topic.as_str()),
        _ => sentence,
    };
    let filtered = query.is_some() || kind.is_some() || topic.is_some() || closed;
    if filtered {
        return html! {
            p { (sentence) " " a href="/items" { "Clear" } }
        };
    }
    html! {
        p { (sentence) }
    }
}

/// The paging links: `Newer` (the previous page, when not on the first) and
/// `Older` (the next page, when the query returned one item more than the
/// page). Both keep the current kind, topic and closed filter.
fn paging(
    kind: Option<ItemKind>,
    topic: Option<&Topic>,
    closed: bool,
    offset: u32,
    next: bool,
) -> Markup {
    if offset == 0 && !next {
        return Markup::default();
    }
    html! {
        nav class="filters" {
            @if offset > 0 {
                a href=(href(kind, topic, closed, offset.saturating_sub(PAGE_SIZE))) { "Newer" }
            }
            @if next {
                a href=(href(kind, topic, closed, offset.saturating_add(PAGE_SIZE))) { "Older" }
            }
        }
    }
}

/// The list href for the filters and an offset: `/items?kind=…&topic=…&closed=1&offset=…`,
/// every value through [`fmt::pct`].
fn href(kind: Option<ItemKind>, topic: Option<&Topic>, closed: bool, offset: u32) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(kind) = kind {
        parts.push(format!("kind={}", fmt::pct(kind.as_str())));
    }
    if let Some(topic) = topic {
        parts.push(format!("topic={}", fmt::pct(topic.as_str())));
    }
    if closed {
        parts.push("closed=1".to_string());
    }
    if offset > 0 {
        parts.push(format!("offset={offset}"));
    }
    if parts.is_empty() {
        "/items".to_string()
    } else {
        format!("/items?{}", parts.join("&"))
    }
}
