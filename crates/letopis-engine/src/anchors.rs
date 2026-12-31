//! Anchors: the open tasks, events and intentions due by today, for the morning
//! message. Time words create anchors; this is where they come back.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::civil::Date;
use letopis_core::item::{Item, ItemKind};
use letopis_core::ports::ItemQuery;

/// The open, awake tasks and intentions with `due <= today`, and events with `due == today`,
/// overdue first (earliest due first), ties broken by title and then id so the order is stable.
/// Dormant items never anchor, and closed ones are not open. Items whose date comes
/// back never anchor either: a past occurrence rolls over instead of going overdue, and the
/// morning message lists them through their computed occurrence ([`recurring`](crate::morning)).
/// A past event is not overdue: it never anchors the morning.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn anchors_today(deps: &Deps, today: Date) -> Result<Vec<Item>, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Event, ItemKind::Intention],
            awake_only: true,
            ..ItemQuery::default()
        })
        .await?;
    let mut anchors: Vec<Item> = items
        .into_iter()
        .filter(|item| item.repeat.is_none())
        .filter(|item| {
            item.due.is_some_and(|due| {
                if item.kind == ItemKind::Event {
                    due == today
                } else {
                    due <= today
                }
            })
        })
        .collect();
    anchors.sort_by(|a, b| {
        a.due
            .cmp(&b.due)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(anchors)
}
