//! Checking a parsed plan against the store — and simulating it. Every id the plan names
//! exists, a `remove` never targets an already-removed item, a kind change away from
//! `intention` clears the strength with it, and every update's patched item and every
//! create's draft pass the same field rules the store enforces ([`Item::validate`]). All
//! failing ops are reported, not just the first. Nothing is written — a plan that fails
//! here is refused before the store is touched.

use crate::deps::Store;
use crate::error::EngineError;
use letopis_core::change::{ChangeOp, ChangeSet, ItemRef, apply_patch};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus};
use std::collections::{BTreeMap, HashMap};

/// Looks up the collection each `remove_from_collection` op names (by folded name, trimmed)
/// and puts its id into the op; the item must be a member. An unknown name or a
/// non-member item is an error naming the op.
///
/// # Errors
///
/// [`EngineError::Invalid`] with every failing op, one per line;
/// [`EngineError::Store`] when a read fails.
pub async fn resolve_collections(
    store: &dyn Store,
    set: &mut ChangeSet,
    names: &BTreeMap<usize, String>,
) -> Result<(), EngineError> {
    if names.is_empty() {
        return Ok(());
    }
    let known = store.collections().await?;
    let mut errors: Vec<String> = Vec::new();
    for (at, name) in names {
        let folded = name.trim().to_lowercase();
        let Some((collection, _)) = known
            .iter()
            .find(|(collection, _)| collection.name.trim().to_lowercase() == folded)
        else {
            errors.push(format!("op {at}: there is no collection named {name:?}"));
            continue;
        };
        if let Some(ChangeOp::RemoveFromCollection {
            collection: slot,
            item,
            ..
        }) = set.ops.get_mut(*at)
        {
            *slot = collection.id;
            if !store.collection_items(collection.id).await?.contains(item) {
                errors.push(format!(
                    "op {at}: item {item} is not in the collection {name:?}"
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(EngineError::Invalid(errors.join("\n")))
    }
}

/// Checks the plan against the store and simulates every op: the ids exist, no remove
/// hits an already-removed item, a kind change away from `intention` clears the item's
/// strength (tidy's rule — the store's field validation would refuse the run otherwise),
/// and each update applied to its item and each create's draft pass [`Item::validate`].
/// The condition a `waits_for` link gives is set once, when the set is complete —
/// [`crate::waits::record_met`], the same place for every caller.
///
/// # Errors
///
/// [`EngineError::Invalid`] with every failing op, each as `op <index>: <reason>`, joined
/// by newlines; [`EngineError::Store`] when a read fails.
pub async fn check(store: &dyn Store, set: &mut ChangeSet) -> Result<(), EngineError> {
    let mut ids: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        match op {
            ChangeOp::Update { id, patch, .. } => {
                ids.push(*id);
                if let Some(Some(ItemRef::Existing(project))) = &patch.project {
                    ids.push(*project);
                }
            }
            ChangeOp::Remove { id, .. } | ChangeOp::RemoveFromCollection { item: id, .. } => {
                ids.push(*id);
            }
            ChangeOp::Link { from, to, .. } => {
                for end in [from, to] {
                    if let ItemRef::Existing(id) = *end {
                        ids.push(id);
                    }
                }
            }
            ChangeOp::Create { draft, .. } => {
                if let Some(ItemRef::Existing(project)) = draft.project {
                    ids.push(project);
                }
            }
            _ => {}
        }
    }
    let found = if ids.is_empty() {
        Vec::new()
    } else {
        store.items_by_id(&ids).await?
    };
    let by_id: HashMap<ItemId, &Item> = found.iter().map(|item| (item.id, item)).collect();
    // Placeholder ids for the set's creates, so a `new` ref resolves while simulating:
    // the created item has no real id until the run applies.
    let created: Vec<Option<ItemId>> = set
        .ops
        .iter()
        .map(|op| match op {
            ChangeOp::Create { .. } => Some(ItemId::new()),
            _ => None,
        })
        .collect();
    let mut errors: Vec<String> = Vec::new();
    for (at, op) in set.ops.iter_mut().enumerate() {
        match op {
            ChangeOp::Create { draft, .. } => {
                if let Err(e) = draft.validate() {
                    errors.push(format!("op {at}: {e}"));
                }
            }
            ChangeOp::Update { id, patch, .. } => {
                let Some(item) = by_id.get(id).copied() else {
                    errors.push(format!("op {at}: item {id} does not exist"));
                    continue;
                };
                // Strength belongs to intentions alone: a kind change away from
                // `intention` clears it, as the tidy path does — imported intentions
                // carry one (a someday strength, say), and the store would refuse the
                // whole run.
                if let Some(kind) = patch.kind
                    && kind != ItemKind::Intention
                    && item.strength.is_some()
                {
                    patch.strength = Some(None);
                }
                let mut simulated = item.clone();
                if let Err(e) = apply_patch(&mut simulated, patch, &created) {
                    errors.push(format!("op {at}: {e}"));
                    continue;
                }
                if let Err(e) = simulated.validate() {
                    errors.push(format!("op {at}: {e}"));
                }
            }
            ChangeOp::Remove { id, .. } => {
                let Some(item) = by_id.get(id).copied() else {
                    errors.push(format!("op {at}: item {id} does not exist"));
                    continue;
                };
                if item.status == ItemStatus::Removed {
                    errors.push(format!("op {at}: \"{}\" is already removed", item.title));
                }
            }
            _ => {}
        }
    }
    if !errors.is_empty() {
        return Err(EngineError::Invalid(errors.join("\n")));
    }
    Ok(())
}
