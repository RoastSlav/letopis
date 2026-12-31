//! The "Today" and "Last changes" sections: tasks and events due today
//! in the user's zone, then the overdue tasks, at most [`TODAY_SHOWN`] with the
//! rest in a `<details>` "Show all" on the same page; then the five newest
//! runs, each linking to its log page. A sensitive item stands in Today only
//! while the session shows sensitive — off, it leaves no trace.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::item::Sensitivity;
use letopis_core::ports::AdminError;
use letopis_core::status::StatusView;
use letopis_engine::api_reads::{Agenda, AgendaEntry};
use letopis_engine::error::EngineError;
use maud::{Markup, html};
use std::cmp::Ordering;

use crate::fmt;
use crate::labels;
use crate::list::{self, Col, Role, list};

/// How many Today entries stand in the list; the rest sit in the `<details>`
/// "Show all".
pub(super) const TODAY_SHOWN: usize = 8;

/// Whether an entry stands in Today: a sensitive item only while the session
/// shows sensitive — off, it leaves no trace, no row and no count.
fn visible_entry(entry: &AgendaEntry, show_sensitive: bool) -> bool {
    show_sensitive || entry.item.sensitivity != Sensitivity::Sensitive
}

/// One Today row: the title linking to the item, and the "When" cell: the time of a timed entry, nothing for an untimed one, and
/// "overdue since <date>" in `span.is-bad` for an overdue one — the date in a
/// `<time>`, the list's nowrap.
fn today_cell(entry: &AgendaEntry, overdue: bool) -> Vec<Markup> {
    let when = if overdue {
        html! {
            span class="is-bad" {
                "overdue since "
                time datetime=(entry.date.to_string()) { (entry.date) }
            }
        }
    } else if let Some(at) = entry.item.due_time {
        html! { (at.strftime("%H:%M")) }
    } else {
        Markup::default()
    };
    vec![
        html! {
            a href=(format!("/items/{}", entry.item.id)) { (entry.item.title) }
        },
        when,
    ]
}

/// The section: today's timed entries first, by time, then the untimed ones,
/// then the overdue ones, oldest first; the agenda read failed stands as
/// "Could not read this." in its place.
pub(super) fn today(agenda: &Result<Agenda, EngineError>, show_sensitive: bool) -> Markup {
    let Ok(agenda) = agenda else {
        return html! {
            section {
                h2 { "Today" }
                p { "Could not read this." }
            }
        };
    };
    let mut today_entries: Vec<&AgendaEntry> = agenda
        .upcoming
        .iter()
        .filter(|entry| entry.date == agenda.today && visible_entry(entry, show_sensitive))
        .collect();
    // The timed ones first, by their time; the untimed ones keep the list's
    // order — a stable sort holds both.
    today_entries.sort_by(|a, b| match (a.item.due_time, b.item.due_time) {
        (Some(one), Some(other)) => one.cmp(&other),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    let mut rows: Vec<(&AgendaEntry, bool)> = today_entries
        .into_iter()
        .map(|entry| (entry, false))
        .collect();
    rows.extend(
        agenda
            .overdue
            .iter()
            .filter(|entry| visible_entry(entry, show_sensitive))
            .map(|entry| (entry, true)),
    );
    if rows.is_empty() {
        return html! {
            section {
                h2 { "Today" }
                (list::empty("Nothing is due today.", "", None))
            }
        };
    }
    let cols = [Col::new("Item", Role::Title), Col::new("When", Role::Date)];
    let shown_rows: Vec<Vec<Markup>> = rows
        .iter()
        .take(TODAY_SHOWN)
        .map(|(entry, overdue)| today_cell(entry, *overdue))
        .collect();
    let rest: Vec<Vec<Markup>> = rows
        .iter()
        .skip(TODAY_SHOWN)
        .map(|(entry, overdue)| today_cell(entry, *overdue))
        .collect();
    html! {
        section {
            h2 { "Today" }
            (list("Today", &cols, shown_rows))
            @if !rest.is_empty() {
                details {
                    summary { "Show all" }
                    (list("Today", &cols, rest))
                }
            }
        }
    }
}

/// Last changes (through the one list component): the five newest runs,
/// each linking to its log page, with the undone mark. The status read failed:
/// "Could not read this." in its place.
pub(super) fn last_changes(
    status: &Result<StatusView, AdminError>,
    now: Timestamp,
    tz: &TimeZone,
) -> Markup {
    let Ok(view) = status else {
        return html! {
            section {
                h2 { "Last changes" }
                p { "Could not read this." }
            }
        };
    };
    let cols = [
        Col::new("Run", Role::Title),
        Col::new("When", Role::Date),
        Col::new("Changes", Role::Num),
        Col::new("State", Role::Status),
    ];
    let rows: Vec<Vec<Markup>> = view
        .recent_runs
        .iter()
        .map(|run| {
            vec![
                html! {
                    a href=(format!("/log/{}", run.run)) {
                        (labels::run(run.kind))
                    }
                },
                fmt::date_cell(run.at, now, tz),
                html! { (run.changes) },
                if run.undone {
                    html! { "undone" }
                } else {
                    Markup::default()
                },
            ]
        })
        .collect();
    html! {
        section {
            h2 { "Last changes" }
            (list("Last changes", &cols, rows))
        }
    }
}
