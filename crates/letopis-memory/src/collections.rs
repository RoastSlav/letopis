//! The collection ops: create, add and remove in `apply`, the reversal in `undo`
//! and the re-apply of an undone undo in [`restore`].

use jiff::Timestamp;
use letopis_core::change::{
    AppliedChange, ChangeOp, ChangeRecord, ChangeSet, CollectionRef, ItemRef, resolve,
};
use letopis_core::collection::Collection;
use letopis_core::error::StoreError;
use letopis_core::ids::{CollectionId, ItemId, RunId};

use super::State;
use super::knowledge::push_row;

/// Resolves a collection reference to a real id. `New(i)` must point at a `CreateCollection`
/// earlier in the same set, which [`ChangeSet::validate`] already checked.
pub(super) fn resolve_collection(
    r: &CollectionRef,
    created: &[Option<CollectionId>],
) -> Result<CollectionId, StoreError> {
    match r {
        CollectionRef::Existing(id) => Ok(*id),
        CollectionRef::New(i) => created.get(*i).copied().flatten().ok_or_else(|| {
            StoreError::Backend(format!(
                "collection ref to op {i}, which made no collection"
            ))
        }),
    }
}

/// One `CreateCollection`: the name is trimmed, unique case-insensitively (a duplicate is a
/// [`StoreError::Conflict`]), and the op index records the new id so later adds can refer to
/// it with `CollectionRef::New`.
pub(super) fn create(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    index: usize,
    op: &ChangeOp,
    created_collections: &mut [Option<CollectionId>],
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let ChangeOp::CreateCollection {
        name, sensitivity, ..
    } = op
    else {
        return Err(StoreError::Backend("create called with another op".into()));
    };
    let name = name.trim().to_string();
    // Unicode case folding, like the Postgres index's `lower()`.
    let folded = name.to_lowercase();
    let duplicate = state
        .collections
        .iter()
        .any(|c| c.name.to_lowercase() == folded);
    if duplicate {
        return Err(StoreError::Conflict(format!(
            "a collection named {name:?} already exists"
        )));
    }
    let id = CollectionId::new();
    state.collections.push(Collection {
        id,
        name: name.clone(),
        sensitivity: *sensitivity,
        created_at: at,
    });
    created_collections[index] = Some(id);
    let mut row_op = op.clone();
    if let ChangeOp::CreateCollection { name: recorded, .. } = &mut row_op {
        *recorded = name;
    }
    let row = push_row(state, run, set, None, Some(id), row_op, None, at)?;
    Ok(AppliedChange {
        change: Some(row.id),
        op_index: index,
        item: None,
    })
}

/// One `AddToCollection`: both ends must exist; a membership already there changes nothing.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per resolved end of the two refs; a struct would hide which end is which"
)]
pub(super) fn add(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    index: usize,
    op: &ChangeOp,
    collection: &CollectionRef,
    item: &ItemRef,
    created: &[Option<ItemId>],
    created_collections: &[Option<CollectionId>],
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let id = resolve_collection(collection, created_collections)?;
    let member = resolve(item, created)?;
    let ChangeOp::AddToCollection { sensitivity, .. } = op else {
        return Err(StoreError::Backend("add called with another op".into()));
    };
    if !state.collections.iter().any(|c| c.id == id) {
        return Err(StoreError::NotFound(format!("collection {id}")));
    }
    if !state.items.contains_key(&member) {
        return Err(StoreError::NotFound(format!("item {member}")));
    }
    // Membership does not change the item, so a Confirmed item may sit in a collection
    // (guards the item's fields, not its memberships).
    let inserted = if state.members.contains(&(id, member)) {
        false
    } else {
        state.members.push((id, member));
        true
    };
    // The run's level and the member's own sensitivity both raise the collection's
    // sticky level, never lower it. The member exists (checked
    // above); a missing entry would fall back to Normal.
    let member_sensitivity = state
        .items
        .get(&member)
        .map(|item| item.sensitivity)
        .unwrap_or_default();
    if let Some(c) = state.collections.iter_mut().find(|c| c.id == id) {
        c.sensitivity = c
            .sensitivity
            .stricter(*sensitivity)
            .stricter(member_sensitivity);
    }
    if !inserted {
        // A re-add writes no log row: undoing it must not remove the older membership.
        return Ok(AppliedChange {
            change: None,
            op_index: index,
            item: Some(member),
        });
    }
    let row_op = ChangeOp::AddToCollection {
        collection: CollectionRef::Existing(id),
        item: ItemRef::Existing(member),
        sensitivity: *sensitivity,
        reason: op.reason().to_string(),
    };
    let row = push_row(state, run, set, Some(member), Some(id), row_op, None, at)?;
    Ok(AppliedChange {
        change: Some(row.id),
        op_index: index,
        item: Some(member),
    })
}

/// Undoing the three collection ops: a created collection goes with its memberships, an
/// undone add drops just its membership, an undone remove puts it back (the collection and
/// the item still exist — undo runs newest row first).
pub(super) fn undo(state: &mut State, row: &ChangeRecord) {
    let (collection, item) = (row.collection, row.item);
    match &row.op {
        ChangeOp::CreateCollection { .. } => {
            if let Some(id) = collection {
                state.collections.retain(|c| c.id != id);
                state.members.retain(|(c, _)| *c != id);
            }
        }
        ChangeOp::AddToCollection { .. } => {
            if let (Some(collection), Some(item)) = (collection, item) {
                state
                    .members
                    .retain(|(c, i)| !(*c == collection && *i == item));
            }
        }
        ChangeOp::RemoveFromCollection { .. } => {
            if let (Some(collection), Some(item)) = (collection, item)
                && state.collections.iter().any(|c| c.id == collection)
                && state.items.contains_key(&item)
                && !state.members.contains(&(collection, item))
            {
                state.members.push((collection, item));
            }
        }
        _ => {}
    }
}

/// Re-applies the add and remove undo rows: an add puts its member back in and
/// raises the collection's level as apply does (already a member → nothing to do; the
/// collection or the item gone → refuse), a remove takes the member out again (not there
/// → nothing to do). Refusals are [`StoreError::Changed`].
pub(super) fn redo(state: &mut State, row: &ChangeRecord) -> Result<(), StoreError> {
    let (Some(collection), Some(item)) = (row.collection, row.item) else {
        return Ok(());
    };
    match &row.op {
        ChangeOp::AddToCollection { sensitivity, .. } => {
            if !state.collections.iter().any(|c| c.id == collection) {
                return Err(StoreError::changed(format!(
                    "collection {collection} is gone"
                )));
            }
            if !state.items.contains_key(&item) {
                return Err(StoreError::changed(format!("item {item} is gone")));
            }
            if !state.members.contains(&(collection, item)) {
                state.members.push((collection, item));
            }
            // The run's level and the member's own sensitivity both raise the
            // collection's sticky level, never lower it, as apply does.
            let member_sensitivity = state
                .items
                .get(&item)
                .map(|item| item.sensitivity)
                .unwrap_or_default();
            if let Some(c) = state.collections.iter_mut().find(|c| c.id == collection) {
                c.sensitivity = c
                    .sensitivity
                    .stricter(*sensitivity)
                    .stricter(member_sensitivity);
            }
            Ok(())
        }
        ChangeOp::RemoveFromCollection { .. } => {
            state
                .members
                .retain(|(c, i)| !(*c == collection && *i == item));
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The created collection's state for the undo row's before-image: the collection
/// and its member ids — `None` when the collection is already gone. Read before any undo
/// arm acts (the caller owns the timing).
pub(super) fn before_json(state: &State, id: CollectionId) -> Option<serde_json::Value> {
    let collection = state.collections.iter().find(|c| c.id == id)?;
    let members: Vec<ItemId> = state
        .members
        .iter()
        .filter(|(c, _)| *c == id)
        .map(|(_, i)| *i)
        .collect();
    Some(serde_json::json!({
        "collection": serde_json::to_value(collection).ok()?,
        "members": members,
    }))
}

/// Re-applies a `CreateCollection` undo row: the collection comes back with the id,
/// name and `created_at` the undo saved, its members that still exist, and the sensitivity
/// as the stricter of the saved one and every restored member's current one. A row from
/// an older version holds no before-image: the id comes from the row, the name and
/// sensitivity from the op, `created_at` from the change row's time, no members. Refuses
/// ([`StoreError::Changed`]) when the id exists or the name is taken since.
pub(super) fn restore(
    state: &mut State,
    row: &ChangeRecord,
    root: &ChangeRecord,
) -> Result<(), StoreError> {
    let Some(id) = row.collection else {
        return Ok(());
    };
    let saved: Option<(Collection, Vec<ItemId>)> = match &row.before {
        Some(before) => Some((
            serde_json::from_value(before.get("collection").cloned().ok_or_else(|| {
                StoreError::Backend("a collection before-image without its collection".into())
            })?)
            .map_err(|e| StoreError::Backend(format!("collection before-image: {e}")))?,
            serde_json::from_value(before.get("members").cloned().ok_or_else(|| {
                StoreError::Backend("a collection before-image without its members".into())
            })?)
            .map_err(|e| StoreError::Backend(format!("collection before-image: {e}")))?,
        )),
        None => None,
    };
    let (name, mut sensitivity, created_at) = match &saved {
        Some((collection, _)) => (
            collection.name.clone(),
            collection.sensitivity,
            collection.created_at,
        ),
        None => {
            let ChangeOp::CreateCollection {
                name, sensitivity, ..
            } = &row.op
            else {
                return Err(StoreError::Backend("create called with another op".into()));
            };
            (name.trim().to_string(), *sensitivity, root.at)
        }
    };
    if state.collections.iter().any(|c| c.id == id) {
        return Err(StoreError::changed(format!("collection {id} exists since")));
    }
    // Unicode case folding, like the Postgres index's `lower()`.
    let folded = name.to_lowercase();
    if state
        .collections
        .iter()
        .any(|c| c.name.to_lowercase() == folded)
    {
        return Err(StoreError::changed(format!(
            "the name of collection {id} is taken since"
        )));
    }
    // The members that still exist, and the level they raise the saved one to.
    let mut members: Vec<ItemId> = Vec::new();
    for member in saved.map(|(_, members)| members).unwrap_or_default() {
        let Some(item) = state.items.get(&member) else {
            continue; // the member is gone: it does not come back
        };
        sensitivity = sensitivity.stricter(item.sensitivity);
        members.push(member);
    }
    state.collections.push(Collection {
        id,
        name,
        sensitivity,
        created_at,
    });
    for member in members {
        state.members.push((id, member));
    }
    Ok(())
}

/// One `RemoveFromCollection`: the membership must be there; the item itself stays.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(super) fn remove(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    index: usize,
    op: &ChangeOp,
    collection: CollectionId,
    item: ItemId,
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let Some(position) = state
        .members
        .iter()
        .position(|(c, i)| *c == collection && *i == item)
    else {
        return Err(StoreError::NotFound(format!(
            "item {item} is not in collection {collection}"
        )));
    };
    state.members.remove(position);
    let row = push_row(
        state,
        run,
        set,
        Some(item),
        Some(collection),
        op.clone(),
        None,
        at,
    )?;
    Ok(AppliedChange {
        change: Some(row.id),
        op_index: index,
        item: Some(item),
    })
}
