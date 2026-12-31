//! What is coming up, and what is overdue, for the HTTP API.

use std::collections::BTreeMap;

use jiff::ToSpan;
use jiff::civil::Date;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind};
use letopis_core::ports::ItemQuery;

use super::{visible, visible_projects};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::item_line::item_line;

/// The window when the request names none, in days.
pub const DEFAULT_DAYS: u32 = 7;
/// The bounds the window is clamped to.
pub const DAYS_RANGE: (u32, u32) = (1, 31);
/// The most upcoming entries returned.
pub const MAX_UPCOMING: usize = 30;
/// The most overdue entries returned.
pub const MAX_OVERDUE: usize = 10;

/// One dated item.
#[derive(Debug, Clone)]
pub struct AgendaEntry {
    /// The date: the due date, or the next occurrence of a repeating item.
    pub date: Date,
    /// The item.
    pub item: Item,
    /// Its one-line form.
    pub line: String,
}

/// The answer to `GET /v1/upcoming`.
#[derive(Debug, Clone)]
pub struct Agenda {
    /// Today in the user's time zone.
    pub today: Date,
    /// Dated items from today to the end of the window, soonest first.
    pub upcoming: Vec<AgendaEntry>,
    /// Live tasks that were due before today, oldest first.
    pub overdue: Vec<AgendaEntry>,
}

/// The agenda for the next `days` days (default [`DEFAULT_DAYS`], clamped to
/// [`DAYS_RANGE`]): awake live tasks, events and intentions. A repeating item is dated by
/// its next occurrence, any other by its due date. Overdue are live tasks, not repeating,
/// due before today. An untrusted client never gets a `Sensitive` item.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn upcoming(
    deps: &Deps,
    days: Option<u32>,
    trusted: bool,
) -> Result<Agenda, EngineError> {
    let days = days
        .unwrap_or(DEFAULT_DAYS)
        .clamp(DAYS_RANGE.0, DAYS_RANGE.1);
    let tz = deps.clock.time_zone();
    let today = deps.clock.now().to_zoned_datetime(tz.clone()).date();
    let last = today.checked_add(i64::from(days).days()).unwrap_or(today);
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Event, ItemKind::Intention],
            awake_only: true,
            ..Default::default()
        })
        .await?;
    let mut upcoming: Vec<(Date, Item)> = Vec::new();
    let mut overdue: Vec<(Date, Item)> = Vec::new();
    for item in items {
        if !item.status.is_live() || !visible(&item, trusted) {
            continue;
        }
        if item.repeat.is_some() {
            if let Some(next) = item.next_occurrence(today)
                && next <= last
            {
                upcoming.push((next, item));
            }
        } else if let Some(due) = item.due {
            if due < today {
                if item.kind == ItemKind::Task {
                    overdue.push((due, item));
                }
            } else if due <= last {
                upcoming.push((due, item));
            }
        }
    }
    upcoming.sort_by(|a, b| (a.0, &a.1.title, a.1.id).cmp(&(b.0, &b.1.title, b.1.id)));
    upcoming.truncate(MAX_UPCOMING);
    overdue.sort_by(|a, b| (a.0, &a.1.title, a.1.id).cmp(&(b.0, &b.1.title, b.1.id)));
    overdue.truncate(MAX_OVERDUE);
    let shown: Vec<Item> = upcoming
        .iter()
        .chain(overdue.iter())
        .map(|(_, item)| item.clone())
        .collect();
    let projects = visible_projects(deps, &shown, trusted).await?;
    Ok(Agenda {
        today,
        upcoming: entries(upcoming, &projects, &tz),
        overdue: entries(overdue, &projects, &tz),
    })
}

fn entries(
    dated: Vec<(Date, Item)>,
    projects: &BTreeMap<ItemId, String>,
    tz: &jiff::tz::TimeZone,
) -> Vec<AgendaEntry> {
    dated
        .into_iter()
        .map(|(date, item)| {
            let line = item_line(&item, projects, tz);
            AgendaEntry { date, item, line }
        })
        .collect()
}
