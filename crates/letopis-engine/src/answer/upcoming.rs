//! The dates that come back in the answer context: the awake repeating
//! items, soonest occurrence first, so a question like "what's coming up in
//! March" has them even when its words find nothing. The model reads the month
//! off the item's line — no month names live in this code.
//! They join *after* the search hits and never raise the question's own
//! sensitivity: an item stricter than the question stays out.

use super::collect::Collected;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::civil::Date;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::ports::ItemQuery;

/// Most recurring items the context shows: the soonest ones, by occurrence.
const MAX_RECURRING: usize = 8;

/// Adds the dates that come back to the collected ids: the awake repeating
/// items whose next occurrence is computable, soonest first, at most
/// [`MAX_RECURRING`]. An item stricter than `base` — the question's own
/// sensitivity — stays out: one `Sensitive` birthday must not make every answer
/// `Sensitive`, and nothing else here raises the sensitivity. The caller
/// adds them after the search hits, so they never crowd the hits out.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(super) async fn push_upcoming(
    deps: &Deps,
    today: Date,
    base: Sensitivity,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    let mut dated: Vec<(Date, Item)> = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Event, ItemKind::Intention],
            awake_only: true,
            ..ItemQuery::default()
        })
        .await?
        .into_iter()
        .filter(|item| item.repeat.is_some())
        // Stricter than the question itself: out, whatever else is in the context.
        .filter(|item| base.stricter(item.sensitivity) == base)
        .filter_map(|item| item.next_occurrence(today).map(|next| (next, item)))
        .collect();
    dated.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.title.cmp(&b.1.title))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    for (_, item) in dated.into_iter().take(MAX_RECURRING) {
        collected.push(item.id);
    }
    Ok(())
}
