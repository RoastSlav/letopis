//! The list's rows (through the one list component): `Title |
//! Status | Due | Topics | Kind | Updated`. The title links to the item page
//! and the topics to the topic filter; a sensitive item the session does not
//! show keeps only the non-content cells (kind, status, updated) with the
//! [`sens::HIDDEN`] marker in the title cell — the Due and Topics cells stay
//! empty, and the phone does not show an empty cell.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use letopis_core::item::{Item, ItemKind, Topic};
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::list::{Col, Role, list};
use crate::pages::sens;
use crate::session_mw::Current;

/// The item list: one row per item through the list component.
pub(super) fn item_table(
    items: &[Item],
    current: &Current,
    now: Timestamp,
    tz: &TimeZone,
    today: Date,
) -> Markup {
    let cols = [
        Col::new("Title", Role::Title),
        Col::new("Status", Role::Status),
        Col::new("Due", Role::Date),
        Col::new("Topics", Role::Text),
        Col::new("Kind", Role::Text),
        Col::new("Updated", Role::Date),
    ];
    let rows: Vec<Vec<Markup>> = items
        .iter()
        .map(|item| {
            let mut row = vec![title_cell(item, current), status_cell(item)];
            if sens::shown(current, item.sensitivity) {
                row.push(due_cell(item, today));
                row.push(topic_cell(item));
            } else {
                row.push(Markup::default());
                row.push(Markup::default());
            }
            row.push(html! { (labels::item_kind(item.kind)) });
            row.push(fmt::date_cell(item.updated_at, now, tz));
            row
        })
        .collect();
    list("Items", &cols, rows)
}

/// The title cell's content: the link to the item page, or the hidden marker
/// when the session does not show the item's sensitivity.
fn title_cell(item: &Item, current: &Current) -> Markup {
    if sens::shown(current, item.sensitivity) {
        html! {
            a href=(format!("/items/{}", item.id)) { (item.title) }
        }
    } else {
        html! { (sens::HIDDEN) }
    }
}

/// The Status cell: the kind's first status is the item's usual one —
/// the cell stays empty for it; any other status says its word.
fn status_cell(item: &Item) -> Markup {
    if item.status == item.kind.default_status() {
        return Markup::default();
    }
    html! { (labels::item_status(item.status)) }
}

/// The Due cell's content: the date, and the time of day with it when
/// the item has one — the Date role keeps it from wrapping. An overdue date
/// stands in the bad colour.
fn due_cell(item: &Item, today: Date) -> Markup {
    let mut text = String::new();
    if let Some(date) = item.due {
        text.push_str(&date.strftime("%Y-%m-%d").to_string());
        if let Some(time) = item.due_time {
            text.push(' ');
            text.push_str(&time.strftime("%H:%M").to_string());
        }
    }
    if overdue(item, today) {
        return html! {
            span class="is-bad" { (text) }
        };
    }
    html! { (text) }
}

/// Overdue: a live item with no repeat whose due date stands before
/// today in the user's zone — an event's date is when it happens, not when it
/// is late, and a repeating date comes back on its own.
fn overdue(item: &Item, today: Date) -> bool {
    item.status.is_live()
        && item.repeat.is_none()
        && item.kind != ItemKind::Event
        && item.due.is_some_and(|due| due < today)
}

/// The Topics cell's content: one link per topic to the topic filter,
/// percent-encoded — topics can be non-ASCII (`Topic::parse` keeps any
/// alphanumeric).
fn topic_cell(item: &Item) -> Markup {
    html! {
        @for topic in &item.topics {
            a href=(topic_href(topic)) { (topic.as_str()) }
            " "
        }
    }
}

/// One topic's filter href: `/items?topic=<pct-encoded>`.
fn topic_href(topic: &Topic) -> String {
    format!("/items?topic={}", fmt::pct(topic.as_str()))
}
