//! Step (a) of the waits rule: the condition a `waits_for` link gives, decided once,
//! when the set is complete ([`super::record_met`]).

use super::records::{ItemState, last_waiting_patch, live_after_set, sensitivity_after_set};
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, Relation};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use std::collections::{BTreeMap, HashMap};

/// Where a worded condition goes: an existing item's appended update, or a create's
/// draft, by op index.
#[derive(Clone, Copy)]
enum Slot {
    /// An existing item.
    Existing(ItemId),
    /// A create's draft, by op index.
    New(usize),
}

/// Step (a) of the rule: the condition a `waits_for` link gives —
/// only for a target that stays open after the set, the first open one wins. A source
/// the set already words — a patch of its own, a condition the message or the plan
/// wrote — and a source with a stored condition keep their words; a source that is not
/// a task or an intention, or is not live after the set, gets nothing. An existing
/// source gets an `Update` appended; a created source the title on its draft. A
/// condition taken from a target's title is that target's text: a `Sensitive` target
/// raises a `Normal` source to `Sensitive` in the same change; a `Normal` target raises nothing.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(super) async fn set_link_conditions(
    deps: &Deps,
    set: &mut ChangeSet,
) -> Result<(), EngineError> {
    // The links, in op order.
    let links: Vec<(ItemRef, ItemRef)> = set
        .ops
        .iter()
        .filter_map(|op| match op {
            ChangeOp::Link {
                from, to, relation, ..
            } if *relation == Relation::WaitsFor => Some((*from, *to)),
            _ => None,
        })
        .collect();
    if links.is_empty() {
        return Ok(());
    }
    // The existing ends, read once.
    let mut ids: Vec<ItemId> = Vec::new();
    for (from, to) in &links {
        for end in [from, to] {
            if let ItemRef::Existing(id) = *end
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
    }
    let found = if ids.is_empty() {
        Vec::new()
    } else {
        deps.store.items_by_id(&ids).await?
    };
    let by_id: HashMap<ItemId, &Item> = found.iter().map(|item| (item.id, item)).collect();
    // The first open target wins per source.
    let mut existing: BTreeMap<ItemId, (String, bool)> = BTreeMap::new();
    let mut drafts: BTreeMap<usize, (String, bool)> = BTreeMap::new();
    for (from, to) in &links {
        let slot = match from {
            ItemRef::Existing(id) => {
                let Some(item) = by_id.get(id).copied() else {
                    continue;
                };
                if !(item.kind == ItemKind::Task || item.kind == ItemKind::Intention)
                    || !live_after_set(ItemState::Stored(item), set)
                    || last_waiting_patch(*id, set).is_some()
                    || item
                        .waiting_on
                        .as_deref()
                        .is_some_and(|condition| !condition.trim().is_empty())
                {
                    continue;
                }
                Slot::Existing(*id)
            }
            ItemRef::New(index) => {
                let Some(ChangeOp::Create { draft, .. }) = set.ops.get(*index) else {
                    continue;
                };
                if !(draft.kind == ItemKind::Task || draft.kind == ItemKind::Intention)
                    || !live_after_set(ItemState::Draft(draft), set)
                    || draft.waiting_on.is_some()
                {
                    continue;
                }
                Slot::New(*index)
            }
        };
        // The target: open after the set, with its title and its level after the set.
        let (title, sensitive) = match to {
            ItemRef::Existing(id) => {
                let Some(item) = by_id.get(id).copied() else {
                    continue;
                };
                if !live_after_set(ItemState::Stored(item), set) {
                    continue;
                }
                (
                    item.title.clone(),
                    sensitivity_after_set(ItemState::Stored(item), set) == Sensitivity::Sensitive,
                )
            }
            ItemRef::New(index) => {
                let Some(ChangeOp::Create { draft, .. }) = set.ops.get(*index) else {
                    continue;
                };
                if !live_after_set(ItemState::Draft(draft), set) {
                    continue;
                }
                (
                    draft.title.clone(),
                    sensitivity_after_set(ItemState::Draft(draft), set) == Sensitivity::Sensitive,
                )
            }
        };
        // A condition taken from a target's title is that target's text: a Sensitive target raises a source whose own level after
        // the set is Normal.
        let raise = match slot {
            Slot::Existing(id) => {
                sensitive
                    && by_id.get(&id).is_some_and(|item| {
                        sensitivity_after_set(ItemState::Stored(item), set) == Sensitivity::Normal
                    })
            }
            Slot::New(index) => {
                sensitive
                    && set.ops.get(index).is_some_and(|op| match op {
                        ChangeOp::Create { draft, .. } => {
                            sensitivity_after_set(ItemState::Draft(draft), set)
                                == Sensitivity::Normal
                        }
                        _ => false,
                    })
            }
        };
        match slot {
            Slot::Existing(id) => {
                existing.entry(id).or_insert((title, raise));
            }
            Slot::New(index) => {
                drafts.entry(index).or_insert((title, raise));
            }
        }
    }
    // Word the sources: an update for an existing one, the draft for a created one.
    for (id, (title, raise)) in existing {
        set.ops.push(ChangeOp::Update {
            id,
            patch: ItemPatch {
                waiting_on: Some(Some(title.clone())),
                sensitivity: raise.then_some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: format!("waits for {title}"),
        });
    }
    for (index, (title, raise)) in drafts {
        if let Some(ChangeOp::Create { draft, .. }) = set.ops.get_mut(index) {
            draft.waiting_on = Some(title);
            if raise {
                draft.sensitivity = Sensitivity::Sensitive;
            }
        }
    }
    Ok(())
}
