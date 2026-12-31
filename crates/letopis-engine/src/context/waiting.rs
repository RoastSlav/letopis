//! The waiting list the filing context shows and the conditions already in use:
//! the open items that wait on something, their lines, and the
//! bounded "money (3)" list the model reuses instead of writing a new condition — from
//! data, never a list in code.

use super::{NumberedItem, NumberedWaiting};
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Provenance};
use letopis_core::ports::ItemQuery;
use std::collections::BTreeMap;

/// Most waiting items shown to the model.
const MAX_WAITING: usize = 30;
/// How much of a waiting condition goes into its line.
const WAITING_CHARS: usize = 200;
/// Most waiting conditions shown (bounded, most used first).
const MAX_WAITING_VALUES: usize = 20;

/// The open intentions and tasks that wait on a condition, newest first, at most
/// [`MAX_WAITING`]. The store filter reads them bounded — no
/// scan of every open intention and task. Confirmed items are left out: a model run
/// may not change them, so a "met" reply could not be recorded for them without
/// failing the whole filing.
///
/// # Errors
///
/// [`EngineError::Store`] when the item list fails.
pub(super) async fn waiting_items(deps: &Deps) -> Result<Vec<Item>, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Intention, ItemKind::Task],
            awake_only: true,
            has_waiting_on: true,
            limit: MAX_WAITING as u32,
            ..ItemQuery::default()
        })
        .await?;
    Ok(items
        .into_iter()
        .filter(|item| item.provenance != Provenance::Confirmed)
        .take(MAX_WAITING)
        .collect())
}

/// The WAITING ON entries with their numbers: an item already in the numbered
/// list keeps that number, the others continue after the last item number without
/// gaps — one item, one number (rule R12). The id, title, condition and dormant flag
/// ride as data next to the line, so nothing is re-parsed from the text.
pub(super) fn number_waiting(items: &[NumberedItem], waiting: &[Item]) -> Vec<NumberedWaiting> {
    let number_of: BTreeMap<ItemId, usize> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (item.id, index + 1))
        .collect();
    let mut next = items.len() + 1;
    let mut numbered = Vec::with_capacity(waiting.len());
    for item in waiting {
        let number = match number_of.get(&item.id) {
            Some(number) => *number,
            None => {
                let taken = next;
                next += 1;
                taken
            }
        };
        numbered.push(NumberedWaiting {
            id: item.id,
            number,
            title: item.title.clone(),
            waiting_on: item.waiting_on.clone().unwrap_or_default(),
            dormant: item.dormant,
            line: render_waiting_line(number, item),
        });
    }
    numbered
}

/// The waiting condition for a line: trimmed, newlines as spaces, cut to
/// [`WAITING_CHARS`] — `None` when the item carries no non-blank condition. Shared
/// by the answer's line ([`crate::answer::render`]) and [`crate::item_line`], so both
/// show what an item waits on the same way.
pub(crate) fn waiting_attr(item: &Item) -> Option<String> {
    let condition = item.waiting_on.as_deref()?.trim();
    if condition.is_empty() {
        return None;
    }
    let cut: String = condition.chars().take(WAITING_CHARS).collect();
    Some(cut.replace('\n', " "))
}

/// One waiting line: `[41] "New lens" waits on: money / bonus`.
pub(super) fn render_waiting_line(number: usize, item: &Item) -> String {
    let condition: String = item
        .waiting_on
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(WAITING_CHARS)
        .collect();
    format!("[{number}] \"{}\" waits on: {condition}", item.title)
}

/// The waiting conditions in use on the live items, "money (3)", most used first then by
/// name, at most [`MAX_WAITING_VALUES`] — from the store's grouped query, so the counts
/// cover every live item, not just the shown slice: the model
/// reuses one, so "money" and "cash" never split a scope.
///
/// # Errors
///
/// [`EngineError::Store`] when the query fails.
pub(super) async fn waiting_values(deps: &Deps) -> Result<Vec<String>, EngineError> {
    let values = deps
        .store
        .waiting_on_values(MAX_WAITING_VALUES as u32)
        .await?;
    Ok(values
        .into_iter()
        .map(|(value, count)| format!("{value} ({count})"))
        .collect())
}
