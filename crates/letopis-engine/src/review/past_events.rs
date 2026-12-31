//! Past-event review cards: an open event whose day has passed gets one
//! card asking what happened. Asked once per event day; never shown as overdue.

use super::Card;
use super::cards;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::civil::{Date, Time};
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind};
use letopis_core::ports::ItemQuery;
use std::collections::BTreeMap;

/// Past scheduled events whose day has passed and that were never asked about this
/// event day: one card each. "Asked once" is per due date: an Event ask
/// counts only when it was made on or after the start of the user's local day after
/// the event's due date, so a moved event can be asked about its new day.
pub(super) async fn cards(deps: &Deps, today: Date) -> Result<Vec<Card>, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Event],
            awake_only: true,
            ..ItemQuery::default()
        })
        .await?;
    let mut due: Vec<Item> = items
        .into_iter()
        .filter(|item| item.repeat.is_none())
        .filter(|item| item.due.is_some_and(|d| d < today))
        .filter(|item| item.status.is_live())
        .collect();
    if due.is_empty() {
        return Ok(Vec::new());
    }
    due.sort_by(|a, b| {
        a.due
            .cmp(&b.due)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });

    // One read: fetch asks once, covering the oldest event's
    // question day. An ask counts only when made on/after the local day after that
    // event's due date (fix 1), so the oldest due+1 start is a safe lower bound.
    let zone = deps.clock.time_zone();
    let oldest_due = due
        .iter()
        .filter_map(|item| item.due)
        .min()
        .unwrap_or(today);
    let window_start = day_after_start(&zone, oldest_due, deps.clock.now());
    let asks = deps.store.asks_since(window_start).await?;
    let mut asked_at: BTreeMap<ItemId, Timestamp> = BTreeMap::new();
    for ask in &asks {
        if ask.surface != AskSurface::Event {
            continue;
        }
        let Some(item) = ask.subject_item else {
            continue;
        };
        asked_at
            .entry(item)
            .and_modify(|at| {
                if ask.asked_at > *at {
                    *at = ask.asked_at;
                }
            })
            .or_insert(ask.asked_at);
    }

    let mut out = Vec::new();
    for item in due {
        let Some(due_day) = item.due else {
            continue;
        };
        let cutoff = day_after_start(&zone, due_day, deps.clock.now());
        if asked_at.get(&item.id).is_some_and(|at| *at >= cutoff) {
            continue;
        }
        out.push(cards::event_card(&item));
    }
    Ok(out)
}

/// The start of the user's local day after `due`: the earliest moment an ask about
/// that due date counts. A missing/ambiguous local midnight falls back to `fallback`.
fn day_after_start(zone: &jiff::tz::TimeZone, due: Date, fallback: Timestamp) -> Timestamp {
    let next = due
        .checked_add(SignedDuration::from_hours(24))
        .unwrap_or(due);
    zone.to_timestamp(Time::midnight().to_datetime(next))
        .unwrap_or(fallback)
}
