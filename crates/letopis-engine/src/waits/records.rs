//! Step (b) of the waits rule and its helpers: the items the set ends now, the stored
//! waiters, and the met records ([`met_records`]). Step (a) — the condition a `waits_for`
//! link gives — lives in [`super::conditions`]; [`super::record_met`] runs both, when
//! the set is complete.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::filing::{FACT_CAP, MetWaiting};
use crate::focus::WAITING_MET_REASON;
use crate::text;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, Relation};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::ports::ItemQuery;

/// One met record a closure produces: the waiting item, its dormant flag (the record
/// sets it to itself, so the log row is not an empty patch), the condition it waited
/// on (read before the record clears it) and what the receipt and the reply say.
#[derive(Debug, Clone, PartialEq)]
pub struct MetRecord {
    /// The item that was waiting.
    pub item: ItemId,
    /// Its dormant flag, set to itself by the record.
    pub dormant: bool,
    /// The receipt's `↺` line data: the title and the condition it waited on.
    pub met: MetWaiting,
}

impl MetRecord {
    /// The `↺` line the receipt shows for this record: `↺ "<title>" was waiting
    /// on <condition> — still want it?`, cut char-safely like every short line (R13).
    #[must_use]
    pub fn line(&self) -> String {
        text::cut(
            &format!(
                "↺ \"{}\" was waiting on {} — still want it?",
                self.met.title, self.met.waiting_on
            ),
            200,
        )
    }
}

/// The items an op of `set` takes out of life or removes: every item an update takes to
/// a status that is no longer live, and every removed item — in op order, without
/// duplicates. These are the candidates for "ended now"; [`ended_now`] judges them
/// against what the store holds.
fn closing_ids(set: &ChangeSet) -> Vec<ItemId> {
    let mut closed: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        match op {
            ChangeOp::Update { id, patch, .. } => {
                if let Some(status) = patch.status
                    && !status.is_live()
                    && !closed.contains(id)
                {
                    closed.push(*id);
                }
            }
            ChangeOp::Remove { id, .. } if !closed.contains(id) => {
                closed.push(*id);
            }
            _ => {}
        }
    }
    closed
}

/// The items `set` ends now: live before it, not live after it. An
/// item already closed before the set ends nothing now — nothing ended in this run, so
/// no record rides on a link to it.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn ended_now(deps: &Deps, set: &ChangeSet) -> Result<Vec<ItemId>, EngineError> {
    let candidates = closing_ids(set);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let items = deps.store.items_by_id(&candidates).await?;
    Ok(candidates
        .into_iter()
        .filter(|id| {
            items.iter().any(|item| {
                item.id == *id
                    && item.status.is_live()
                    && !live_after_set(ItemState::Stored(item), set)
            })
        })
        .collect())
}

/// An item's state the set acts on: a stored item, or a create's draft (one function judges both).
pub(super) enum ItemState<'a> {
    /// A stored item, as the store holds it.
    Stored(&'a Item),
    /// A create's draft, before it has an id.
    Draft(&'a ItemDraft),
}

/// Whether an item is live once `set` applies: a `Remove` ends it;
/// else the set's last status patch for it, a create's own status, else the stored
/// status. A target the set closes and reopens is live after the set.
pub(super) fn live_after_set(state: ItemState<'_>, set: &ChangeSet) -> bool {
    match state {
        ItemState::Stored(item) => {
            if set
                .ops
                .iter()
                .any(|op| matches!(op, ChangeOp::Remove { id, .. } if *id == item.id))
            {
                return false;
            }
            set.ops
                .iter()
                .rev()
                .find_map(|op| match op {
                    ChangeOp::Update { id, patch, .. } if *id == item.id => patch.status,
                    _ => None,
                })
                .unwrap_or(item.status)
                .is_live()
        }
        ItemState::Draft(draft) => draft
            .status
            .unwrap_or(draft.kind.default_status())
            .is_live(),
    }
}

/// An item's sensitivity once `set` applies: the set's last
/// sensitivity patch for it, else the create's draft level or the stored one. A
/// condition taken from a target's title is that target's level after the set, and a
/// source is raised only when its own level after the set is `Normal`.
pub(super) fn sensitivity_after_set(state: ItemState<'_>, set: &ChangeSet) -> Sensitivity {
    match state {
        ItemState::Stored(item) => set
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                ChangeOp::Update { id, patch, .. } if *id == item.id => patch.sensitivity,
                _ => None,
            })
            .unwrap_or(item.sensitivity),
        ItemState::Draft(draft) => draft.sensitivity,
    }
}

/// The live items that wait for any of `targets` through a [`Relation::WaitsFor`]
/// link: the waiting list the store holds (live items with a `waiting_on` condition —
/// every waits_for item carries one, the engine sets it from the target's title when
/// the set is complete), each checked by its links. Bounded reads: one list query, one
/// `links` read per waiting item.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn waiters(deps: &Deps, targets: &[ItemId]) -> Result<Vec<Item>, EngineError> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Intention],
            has_waiting_on: true,
            ..ItemQuery::default()
        })
        .await?;
    let mut waiters = Vec::new();
    for item in items {
        for link in deps.store.links(item.id).await? {
            if link.relation == Relation::WaitsFor && targets.contains(&link.to) {
                waiters.push(item);
                break;
            }
        }
    }
    Ok(waiters)
}

/// The met records: one per **stored** waiter whose target the set ends now — an item
/// linked and waiting before this set, met when its target ends, unless the set changes
/// its `waiting_on` to another value or null (a source that never
/// waited gets no record — nothing ended for it; the link the set makes is stored and
/// that is all). Never for an item the set already ends or already records met (the
/// filing's "met" numbers and this helper cannot double-record one item).
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(super) async fn met_records(
    deps: &Deps,
    set: &ChangeSet,
) -> Result<Vec<MetRecord>, EngineError> {
    let ended = ended_now(deps, set).await?;
    if ended.is_empty() {
        return Ok(Vec::new());
    }
    let waiters = waiters(deps, &ended).await?;
    let recorded: Vec<ItemId> = set
        .ops
        .iter()
        .filter_map(|op| match op {
            ChangeOp::Update { id, reason, .. } if reason.starts_with(WAITING_MET_REASON) => {
                Some(*id)
            }
            _ => None,
        })
        .collect();
    let mut records: Vec<MetRecord> = Vec::new();
    for item in &waiters {
        if ended.contains(&item.id) || recorded.contains(&item.id) {
            continue;
        }
        let Some(condition) = stored_waiter_condition(item, set) else {
            continue;
        };
        records.push(met_record(item, &condition));
    }
    Ok(records)
}

/// The condition a stored waiter's record carries, or `None` when the set's patches
/// rewrite its condition to another value or null — then the set's words stand and
/// nothing is recorded. The set's last patch on the condition wins; a
/// patch restating the stored condition leaves it to be recorded.
fn stored_waiter_condition(item: &Item, set: &ChangeSet) -> Option<String> {
    match last_waiting_patch(item.id, set) {
        Some(Some(condition)) => item
            .waiting_on
            .clone()
            .filter(|stored| *stored == condition),
        Some(None) => None,
        None => item.waiting_on.clone(),
    }
}

/// The set's last patch on an item's condition, if any.
pub(super) fn last_waiting_patch(id: ItemId, set: &ChangeSet) -> Option<Option<String>> {
    set.ops.iter().rev().find_map(|op| match op {
        ChangeOp::Update {
            id: patched, patch, ..
        } if *patched == id && patch.waiting_on.is_some() => patch.waiting_on.clone(),
        _ => None,
    })
}

/// One met record for `item` waiting on `condition`.
fn met_record(item: &Item, condition: &str) -> MetRecord {
    MetRecord {
        item: item.id,
        dormant: item.dormant,
        met: MetWaiting {
            title: item.title.clone(),
            waiting_on: text::cut(condition, FACT_CAP),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::change::{ItemPatch, RunKind};
    use letopis_core::item::ItemStatus;

    /// `closing_ids` takes the closed statuses and the removals, in order, once each.
    #[test]
    fn closing_ids_reads_statuses_and_removals() {
        let a = ItemId::new();
        let b = ItemId::new();
        let c = ItemId::new();
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![
                ChangeOp::Update {
                    id: a,
                    patch: ItemPatch {
                        status: Some(ItemStatus::Done),
                        ..ItemPatch::default()
                    },
                    reason: "done".into(),
                },
                ChangeOp::Update {
                    id: b,
                    patch: ItemPatch {
                        status: Some(ItemStatus::Open),
                        ..ItemPatch::default()
                    },
                    reason: "still open".into(),
                },
                ChangeOp::Remove {
                    id: c,
                    reason: "duplicate".into(),
                },
                ChangeOp::Remove {
                    id: c,
                    reason: "again".into(),
                },
            ],
            role: None,
            model: None,
        };
        assert_eq!(closing_ids(&set), vec![a, c]);
    }
}
