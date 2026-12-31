//! The item page: `GET /items/{id}` — one item with its text
//! first: the title, one line of kind, status, due, project and person, the
//! body as Markdown, then "Details" with only the fields that have a value and
//! mean something day to day, then the relations and the past ([`item_parts`]),
//! and last the closed "More about this record" part with the record's inner
//! fields. The link field is a real link only for an `http`/`https` address
//! ([`web_link`]); every other field is maud-interpolated text and the body
//! goes through [`markdown::render`], which escapes every piece of its source
//! text. A `Sensitive` item with the session's toggle off renders the notice
//! alone — the inbox's words and its reveal button. The page makes a constant
//! number of port calls: one `items_by_id` over the project, the person, every
//! link's other end and every history row's named items.

use std::collections::HashMap;
use std::str::FromStr;

use axum::Router;
use axum::extract::Extension;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use letopis_core::collection::Collection;
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::{Item, ItemKind, ItemStatus, Topic};
use letopis_core::repeat::Repeat;
use maud::{Markup, html};
use serde::Serialize;

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::markdown;
use crate::pages::internal_error;
use crate::pages::item_parts::{captures, collections, history, links, other_title};
use crate::pages::json_view::json_leaves;
use crate::pages::log::plain_words;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;

/// The item page's route: `GET /items/{id}`. It lives in `protected` like
/// every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/items/{id}", get(item_page))
}

/// `GET /items/{id}`: the item in full. A non-uuid or unknown id is the plain
/// 404; a store failure is the plain 500 ([`internal_error`]).
pub async fn item_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(raw): Path<String>,
) -> Response {
    let id = match ItemId::from_str(&raw) {
        Ok(id) => id,
        Err(_) => return not_found(),
    };
    show(&state, &current, id, None, StatusCode::OK).await
}

/// The whole item page for `id` at `status`: the reads, the sensitivity rule
/// and the body. `notice` renders above the heading when there is one — the
/// status press's conflict message ([`super::edit`]); a sensitive item the
/// session does not show renders [`sensitive_notice`] alone — no fields, no links, no
/// history, and the status never rides through here.
pub(crate) async fn show(
    state: &WebState,
    current: &Current,
    id: ItemId,
    notice: Option<Markup>,
    status: StatusCode,
) -> Response {
    let item = match state.deps.store.item(id).await {
        Ok(Some(item)) => item,
        Ok(None) => return not_found(),
        Err(error) => return internal_error("item", &error),
    };
    if !sens::shown(current, item.sensitivity) {
        return sensitive_notice(current, state.deps.clock.now(), &item, status);
    }
    let link_rows = match state.deps.store.links(id).await {
        Ok(link_rows) => link_rows,
        Err(error) => return internal_error("item", &error),
    };
    let in_collections = match state.deps.store.collections_of(id).await {
        Ok(in_collections) => in_collections,
        Err(error) => return internal_error("item", &error),
    };
    // The history first: its rows' ops name items the batched read must
    // return too, so the reason rule checks them without a second read.
    let mut history_rows = match state.deps.store.item_history(id).await {
        Ok(history_rows) => history_rows,
        Err(error) => return internal_error("item", &error),
    };
    // The one batched title read: the project, the person, every link's
    // other end and every history row's named items, in one `items_by_id`
    // call — a constant number of port calls for the page, never one query
    // per link.
    let mut wanted: Vec<ItemId> = Vec::new();
    wanted.extend([item.project, item.person].into_iter().flatten());
    for link in &link_rows {
        wanted.push(if link.from == id { link.to } else { link.from });
    }
    for record in &history_rows {
        wanted.extend(sens::named_ids(&record.op, record.before.as_ref()));
    }
    let by_id_items = match state.deps.store.items_by_id(&wanted).await {
        Ok(by_id_items) => by_id_items,
        Err(error) => return internal_error("item", &error),
    };
    let by_id: HashMap<ItemId, &Item> = by_id_items.iter().map(|item| (item.id, item)).collect();
    let source_captures = match state.deps.store.captures_by_ids(&item.captures).await {
        Ok(source_captures) => source_captures,
        Err(error) => return internal_error("item", &error),
    };
    // The collections a history row names: one `collections` read for the
    // page, made only when such a row is there — the row's reason follows the
    // collection's current level, and a collection that is gone hides it.
    let collection_rows = if history_rows.iter().any(sens::is_collection_row) {
        match state.deps.store.collections().await {
            Ok(rows) => rows,
            Err(error) => return internal_error("item", &error),
        }
    } else {
        Vec::new()
    };
    let by_collection: HashMap<CollectionId, &Collection> = collection_rows
        .iter()
        .map(|(collection, _)| (collection.id, collection))
        .collect();
    // The store returns the history oldest first; the page shows it newest first.
    history_rows.reverse();
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let today = state.deps.clock.today();
    let ctx = Ctx::from_current(current, now, &format!("/items/{id}"));
    let csrf = ctx.session.as_ref().map(|s| s.csrf.as_str()).unwrap_or("");
    let body = html! {
        @if let Some(notice) = notice {
            (notice)
        }
        h1 { (item.title) }
        (meta_line(&item, &by_id, current, today))
        (actions(&item, id, csrf))
        (body_markdown(&item))
        (details(&item))
        (links(&link_rows, id, &by_id, current))
        (collections(&in_collections, current))
        (captures(&source_captures, current, &tz))
        (history(&history_rows, &by_id, &by_collection, current, &tz, now))
        (record_details(&item, now, &tz))
    };
    (status, layout::page(&ctx, "Item", Some(Nav::Items), body)).into_response()
}

/// The line under the title: the kind, the status as a tag, the due date
/// saying what it is ([`due_cell`]), then the project as "project <link>" and
/// the person as "with <link>", each linking to its page. A removed item keeps
/// its line — the status tag says "Removed".
fn meta_line(
    item: &Item,
    by_id: &HashMap<ItemId, &Item>,
    current: &Current,
    today: Date,
) -> Markup {
    html! {
        p class="page-line" {
            (labels::item_kind(item.kind))
            " · "
            span class="tag" { (labels::item_status(item.status)) }
            @if let Some(due) = item.due {
                " · "
                (due_cell(item, due, today))
            }
            @if let Some(project) = item.project {
                " · project " (other_title(project, by_id, current))
            }
            @if let Some(person) = item.person {
                " · with " (other_title(person, by_id, current))
            }
        }
    }
}

/// The due cell: the line says what the date is —
/// "due today", "due today 16:30", "due 2026-12-25", and "overdue since
/// 2026-12-05" in the bad colour for an overdue one. An event's date is when
/// it happens, not when it is late, so its words stand without "due" and it is
/// never overdue (rule: a live item with no repeat whose due date
/// stands before today in the user's zone).
fn due_cell(item: &Item, due: Date, today: Date) -> Markup {
    if overdue(item, today) {
        return html! {
            span class="is-bad" {
                "overdue since "
                (due.strftime("%Y-%m-%d").to_string())
            }
        };
    }
    let time = item.due_time.map(|time| time.strftime("%H:%M").to_string());
    let when = match (&time, due == today) {
        (Some(time), true) => format!("today {time}"),
        (None, true) => "today".to_string(),
        (Some(time), false) => format!("{} {time}", due.strftime("%Y-%m-%d")),
        (None, false) => due.strftime("%Y-%m-%d").to_string(),
    };
    if item.kind == ItemKind::Event {
        html! { (when) }
    } else {
        html! { (format!("due {when}")) }
    }
}

/// Whether the item's due date stands before today in the user's zone and
/// the item is one the date is late for (rule, [`due_cell`]).
fn overdue(item: &Item, today: Date) -> bool {
    item.status.is_live()
        && item.repeat.is_none()
        && item.kind != ItemKind::Event
        && item.due.is_some_and(|due| due < today)
}

/// The action row: one button per status the item's kind allows other
/// than the present one and `removed`, each its own form posting the status,
/// the item's `updated_at` as its base and the session's CSRF token; the first
/// is primary for an open task, intention or event, all the rest secondary, and
/// the Edit link closes the row — the way the page leads to the one place the
/// owner edits an item. A repeating item shows no status buttons:
/// finishing it would end the repetition for good, which one press must not do,
/// so its status changes only in the edit form — the Edit link stays. A removed
/// item shows nothing: the editor and the status route answer 404 for it. The row stands on the one wrapping button row (the inbox's), so
/// the buttons fit their place.
fn actions(item: &Item, id: ItemId, csrf: &str) -> Markup {
    if item.status == ItemStatus::Removed {
        return Markup::default();
    }
    // A repeating item gets no status buttons: finishing it would end the
    // repetition for good, which one press must not do — its status changes
    // only in the edit form, which the Edit link still leads to.
    let targets: Vec<ItemStatus> = if item.repeat.is_some() {
        Vec::new()
    } else {
        item.kind
            .statuses()
            .iter()
            .copied()
            .filter(|status| *status != item.status && *status != ItemStatus::Removed)
            .collect()
    };
    let open = matches!(
        item.kind,
        ItemKind::Task | ItemKind::Intention | ItemKind::Event
    ) && item.status == item.kind.default_status();
    let base = item.updated_at.to_string();
    html! {
        div class="inbox-buttons" {
            @for (index, status) in targets.iter().enumerate() {
                form method="post" action=(format!("/items/{id}/status")) {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="status" value=(status.as_str());
                    input type="hidden" name="base" value=(base);
                    @if open && index == 0 {
                        button type="submit" class="btn btn-primary" { (labels::status_action(*status)) }
                    } @else {
                        button type="submit" class="btn btn-secondary" { (labels::status_action(*status)) }
                    }
                }
            }
            a class="btn btn-secondary" href=(format!("/items/{id}/edit")) { "Edit" }
        }
    }
}

/// The notice a sensitive item shows with the toggle off: the shared
/// hidden-page shell ([`super::sensitive_notice`]) — the
/// heading "A sensitive item" and the button that turns the switch on and
/// comes back to this page. Nothing of the item is named: no kind, no id, no
/// fields, no links, no history. It answers at the caller's `status` — the
/// GET's 200, and the status press's conflict keeps its 409: an item that became sensitive meanwhile hides behind the notice
/// with the refusal that stands behind it.
fn sensitive_notice(
    current: &Current,
    now: Timestamp,
    item: &Item,
    status: StatusCode,
) -> Response {
    super::sensitive_notice(
        current,
        now,
        "A sensitive item",
        &format!("/items/{}", item.id),
        "Item",
        Some(Nav::Items),
        status,
    )
}

/// The plain 404: a non-uuid or an unknown item.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}

/// The Details list: only the fields that have a value and mean
/// something to the user day to day — strength, repeat, waiting on, price,
/// link, aliases, acquired, warranty until, topics — in that order. The
/// record's inner fields live in the closed part ([`record_details`]). An item
/// with none of them renders nothing.
fn details(item: &Item) -> Markup {
    let mut rows: Vec<(&str, Markup)> = Vec::new();
    if let Some(strength) = item.strength {
        rows.push(("Strength", html! { (enum_text(&strength)) }));
    }
    if let Some(repeat) = &item.repeat {
        rows.push(("Repeat", html! { (repeat_text(repeat)) }));
    }
    if let Some(waiting_on) = &item.waiting_on {
        rows.push(("Waiting on", html! { (waiting_on) }));
    }
    if let Some(price) = &item.price {
        rows.push(("Price", html! { (price) }));
    }
    if let Some(url) = &item.url {
        rows.push(("Link", html! { (web_link(url)) }));
    }
    if !item.aliases.is_empty() {
        rows.push(("Aliases", html! { (item.aliases.join(", ")) }));
    }
    if let Some(acquired) = item.acquired {
        rows.push(("Acquired", html! { (acquired.to_string()) }));
    }
    if let Some(warranty_until) = item.warranty_until {
        rows.push(("Warranty until", html! { (warranty_until.to_string()) }));
    }
    if !item.topics.is_empty() {
        rows.push((
            "Topics",
            html! {
                @for (index, topic) in item.topics.iter().enumerate() {
                    @if index > 0 {
                        ", "
                    }
                    a href=(topic_href(topic)) { (topic.as_str()) }
                }
            },
        ));
    }
    if rows.is_empty() {
        return Markup::default();
    }
    html! {
        section {
            h2 { "Details" }
            dl class="fields" {
                @for (label, value) in rows {
                    dt { (label) }
                    dd { (value) }
                }
            }
        }
    }
}

/// The closed part at the page's end: "More about this record", the
/// way Home's "System" stands — a `<details>` whose summary carries a real
/// heading. Inside, the record's inner fields: origin, provenance, dormant,
/// sensitivity, created and updated in the user's local time ([`fmt::date_cell`]),
/// and the id.
fn record_details(item: &Item, now: Timestamp, tz: &TimeZone) -> Markup {
    html! {
        details class="system" {
            summary {
                h2 { "More about this record" }
            }
            dl class="fields" {
                dt { "Origin" }
                dd { (enum_text(&item.origin)) }
                dt { "Provenance" }
                dd { (enum_text(&item.provenance)) }
                dt { "Dormant" }
                dd { (if item.dormant { "yes" } else { "no" }) }
                dt { "Sensitivity" }
                dd { (enum_text(&item.sensitivity)) }
                dt { "Created" }
                dd { (fmt::date_cell(item.created_at, now, tz)) }
                dt { "Updated" }
                dd { (fmt::date_cell(item.updated_at, now, tz)) }
                dt { "Id" }
                dd { (item.id.to_string()) }
            }
        }
    }
}

/// The body as rendered Markdown in a `div.md`: [`markdown::render`] builds
/// the markup and escapes every piece of source text, so raw HTML never
/// reaches the page. An empty body renders nothing.
fn body_markdown(item: &Item) -> Markup {
    if item.body.is_empty() {
        return Markup::default();
    }
    html! {
        div class="md" { (markdown::render(&item.body)) }
    }
}

/// The item's link field: an `http`/`https` address is a real link
/// with `rel="noopener noreferrer"`, shown without the scheme; anything else
/// stays plain text. The check is structural — the scheme's bytes, read at a
/// character boundary and case-insensitive — so `javascript:`, `data:` and
/// every other scheme never reaches an `href`.
fn web_link(url: &str) -> Markup {
    for scheme in ["http://", "https://"] {
        if url.len() > scheme.len()
            && url
                .get(..scheme.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
        {
            let shown = &url[scheme.len()..];
            return html! {
                a href=(url) rel="noopener noreferrer" { (shown) }
            };
        }
    }
    html! { (url) }
}

/// The enum's name in plain words: its serialized string with `_` a space. One
/// helper for every string-valued enum (strength, provenance, origin,
/// sensitivity, relation, capture source) — no per-enum text table.
pub(crate) fn enum_text<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => plain_words(&text),
        _ => String::new(),
    }
}

/// The repeat as its JSON leaves joined by `, `: `Item.repeat` is a struct, so
/// `enum_text` cannot render it; no per-rule text table. The run page's
/// recurrence line reads these words too.
pub(super) fn repeat_text(repeat: &Repeat) -> String {
    match serde_json::to_value(repeat) {
        Ok(value) => {
            let (lines, _more) = json_leaves(&value, 10);
            lines.join(", ")
        }
        Err(_) => String::new(),
    }
}

/// One topic's filter href: `/items?topic=<pct-encoded>` — topics can be
/// non-ASCII ([`Topic::parse`] keeps any alphanumeric).
fn topic_href(topic: &Topic) -> String {
    format!("/items?topic={}", fmt::pct(topic.as_str()))
}
