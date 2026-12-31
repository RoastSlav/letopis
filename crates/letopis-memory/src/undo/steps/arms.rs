//! The arm of one change row: writes the row's change back — field-wise, forward, or
//! retracted — and says whether a page row kept the newer page instead. The
//! step order and the row model are in `super`.

use jiff::Timestamp;
use letopis_core::change::{
    ChangeOp, ChangeRecord, ItemRef, Relation, evidence_standing, resolved_id,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ChangeId, ItemId, PageId};
use std::collections::HashSet;

use super::{Act, Pre, State};
use crate::{collections, pages, redo, revert};

/// Writes one act's arm back, and says whether a page row kept the newer page instead: the row to mark undone alone, and whether its redo rows go with it.
pub(super) fn apply(
    state: &mut State,
    act: &Act,
    row: &ChangeRecord,
    pre: &Pre,
    at: Timestamp,
    acted: &HashSet<ChangeId>,
) -> Result<Option<(ChangeId, bool)>, StoreError> {
    match &row.op {
        // The item rows: only the keys the change touched are written
        // back, from the root row's before-image replay; a later change to the same
        // field refuses the whole undo. A re-applied row takes the keys
        // forward instead. The diff comes from the root: an undo row's
        // before-image is the post-change state, so replaying its op on it finds
        // nothing.
        ChangeOp::Create { .. }
        | ChangeOp::Update { .. }
        | ChangeOp::Remove { .. }
        | ChangeOp::MergeTopics { .. } => {
            revert::write(
                state,
                &act.root,
                pre.item.as_ref(),
                acted,
                act.steps != 1,
                at,
            )?;
        }
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            revert_link(state, from, to, *relation, act.steps)?;
        }
        // The three collection ops: see `collections::undo`. Undoing the undo re-applies: the collection comes back as the undo saved it,
        // an add puts its member back, a remove takes it out again.
        ChangeOp::CreateCollection { .. }
        | ChangeOp::AddToCollection { .. }
        | ChangeOp::RemoveFromCollection { .. } => {
            revert_collection(state, act, row)?;
        }
        // Pages: undoing a create deletes the page — the faithful reversal;
        // undoing the undo restores it from this row's before-image (the direction decides, not the page's presence). An undone update
        // writes back only the keys it touched, after checking the
        // world has not changed.
        ChangeOp::CreatePage { .. } => {
            if let Some(id) = row.page {
                revert_page_create(state, id, row, act.steps)?;
            }
        }
        ChangeOp::UpdatePage { .. } => {
            if let Some(id) = row.page {
                return revert_page_update(state, act, id, at, acted);
            }
        }
        // The user marker: undoing the set writes the
        // marker back as it was — or clears it when there was none before, so
        // undoing the filing that made the user clears the marker with it.
        // Undo and redo alike check first: a later standing `SetOwner`
        // change blocks, or a current marker that is neither side.
        ChangeOp::SetOwner { .. } => {
            revert_owner(state, act, row, acted)?;
        }
        // The leftover evidence: the undo puts back the state in the
        // before-image of the row it is given — `attached` true attaches, false
        // detaches — never the item's JSON, so this arm sits before `_`. The
        // detach side narrows: a redo or a new run may have made the
        // evidence stand again since, and then it stays attached.
        ChangeOp::DropEvidence { item, capture, .. } => {
            revert_drop_evidence(state, *item, *capture, row)?;
        }
    }
    Ok(None)
}

/// The link arm: undoing marks the link removed; re-applying brings it back live.
fn revert_link(
    state: &mut State,
    from: &ItemRef,
    to: &ItemRef,
    relation: Relation,
    steps: usize,
) -> Result<(), StoreError> {
    let from = resolved_id(from)?;
    let to = resolved_id(to)?;
    if steps == 1 {
        // re-apply — the link comes back live.
        redo::restore_link(state, from, to, relation);
    } else if let Some((_, removed)) = state
        .links
        .iter_mut()
        .find(|(l, _)| l.from == from && l.to == to && l.relation == relation)
    {
        *removed = true;
    }
    Ok(())
}

/// The collection arm: undoing reverts the collection; undoing the undo
/// re-applies it.
fn revert_collection(state: &mut State, act: &Act, row: &ChangeRecord) -> Result<(), StoreError> {
    if act.steps == 1 {
        if matches!(row.op, ChangeOp::CreateCollection { .. }) {
            collections::restore(state, row, &act.root)?;
        } else {
            collections::redo(state, row)?;
        }
    } else {
        collections::undo(state, row);
    }
    Ok(())
}

/// The page create arm: undoing deletes the page — the faithful reversal; undoing the
/// undo restores it from this row's before-image (the direction decides, not the
/// page's presence).
fn revert_page_create(
    state: &mut State,
    id: PageId,
    row: &ChangeRecord,
    steps: usize,
) -> Result<(), StoreError> {
    if steps == 1 {
        redo::restore_create_page(state, id, row)?;
    } else if state.pages.contains_key(&id) {
        pages::delete(state, id);
    }
    Ok(())
}

/// The page update arm: field-wise, the touched keys of the root row's replay, the
/// version current + 1, the sensitivity never lowered. When the write would be refused
/// and the row never blocks, the newer page stays and the row is marked undone
/// alone — the kept pair names the row and whether its redo rows go with it.
fn revert_page_update(
    state: &mut State,
    act: &Act,
    id: PageId,
    at: Timestamp,
    acted: &HashSet<ChangeId>,
) -> Result<Option<(ChangeId, bool)>, StoreError> {
    let never = revert::page_row_never_blocks(state, &act.root);
    match revert::page_write(state, &act.root, id, act.steps != 1, acted, at) {
        Ok(()) => Ok(None),
        Err(StoreError::Changed { .. }) if never => Ok(Some(if act.steps == 1 {
            (act.sel.id, false)
        } else {
            (act.root.id, true)
        })),
        Err(e) => Err(e),
    }
}

/// The user marker arm: checks first, then writes the marker back as it was —
/// or clears it when there was none before.
fn revert_owner(
    state: &mut State,
    act: &Act,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Result<(), StoreError> {
    redo::refuse_owner_changed(state, &act.sel, &act.root, act.steps, acted)?;
    match &row.before {
        Some(value) => {
            state
                .kv
                .insert(letopis_core::pages::ME_OWNER_KEY.to_string(), value.clone());
        }
        None => {
            state.kv.remove(letopis_core::pages::ME_OWNER_KEY);
        }
    }
    Ok(())
}

/// The leftover evidence arm: puts back the state in the row's before-image —
/// `attached` true attaches, false detaches — never the item's JSON. The detach side
/// narrows: a redo or a new run may have made the evidence stand again since,
/// and then it stays attached.
fn revert_drop_evidence(
    state: &mut State,
    item: ItemId,
    capture: CaptureId,
    row: &ChangeRecord,
) -> Result<(), StoreError> {
    let attached = row
        .before
        .as_ref()
        .and_then(|before| before.get("attached"))
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| {
            StoreError::Backend("a drop_evidence row without its attached flag".into())
        })?;
    if attached {
        if let Some(item) = state.items.get_mut(&item)
            && !item.captures.contains(&capture)
        {
            item.captures.push(capture);
        }
    } else {
        let history: Vec<ChangeRecord> = state
            .log
            .iter()
            .filter(|row| row.item == Some(item))
            .cloned()
            .collect();
        if matches!(evidence_standing(&history, capture), Some(false))
            && let Some(item) = state.items.get_mut(&item)
        {
            item.captures.retain(|kept| kept != &capture);
        }
    }
    Ok(())
}
