//! The re-apply side of undo in the memory store: undoing an undo. An undo
//! row re-applies the change row it undid — field-wise, only the keys the
//! change touched — while a run that only reverts keeps the arms in [`super::undo`].

use letopis_core::{
    change::{ChangeOp, ChangeRecord, ItemRef, Relation, RunKind},
    error::{LaterChange, StoreError},
    ids::{ChangeId, ItemId, PageId},
    pages::PageState,
};
use std::collections::HashSet;

use super::{State, pages};

/// Re-applies a link row: the link comes back live. A link another run added
/// meanwhile is already live and stays as it is — never a refusal.
pub(super) fn restore_link(state: &mut State, from: ItemId, to: ItemId, relation: Relation) {
    if let Some((_, removed)) = state
        .links
        .iter_mut()
        .find(|(l, _)| l.from == from && l.to == to && l.relation == relation)
    {
        *removed = false;
    }
}

/// Re-applies a `CreatePage` undo row: the page comes back from the undo row's
/// before-image. Refuses ([`StoreError::Changed`]) when the page exists or another page
/// holds its scope.
pub(super) fn restore_create_page(
    state: &mut State,
    id: PageId,
    row: &ChangeRecord,
) -> Result<(), StoreError> {
    if state.pages.contains_key(&id) {
        return Err(StoreError::changed(format!("page {id} exists since")));
    }
    let Some(before) = &row.before else {
        return Ok(());
    };
    let restored: PageState = serde_json::from_value(before.clone())
        .map_err(|e| StoreError::Backend(format!("page before-image: {e}")))?;
    if pages::scope_taken_by_other(state, id, &restored.scope) {
        return Err(StoreError::changed(format!(
            "the scope of page {id} is held since"
        )));
    }
    pages::restore(state, id, before)
}

/// The marker checks, undo and redo alike: a later standing `SetOwner` change
/// blocks and names it, or a current marker that is neither side blocks. Replaces
/// world-changed check.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing `SetOwner` change stands or the current
/// marker holds a value the undo never left. Nothing of the whole undo is written then.
pub(super) fn refuse_owner_changed(
    state: &State,
    sel: &ChangeRecord,
    root: &ChangeRecord,
    steps: usize,
    acted: &HashSet<ChangeId>,
) -> Result<(), StoreError> {
    // Check 1: a later standing SetOwner change (A1e's definition, any item) blocks.
    let later = later_owner_standings(state, root, acted);
    if let Some(l) = newest(&later) {
        return Err(StoreError::Changed {
            detail: format!("the owner marker changed since by {}", l.id),
            later: Some(LaterChange {
                run: l.run,
                kind: l.run_kind,
                at: l.at,
            }),
        });
    }
    // Check 2: the current marker must be a side — the value being set or the value the
    // undo came from. Reverting an old row whose op holds an unresolved ref: the side
    // from the op is unknown, skip.
    let current = marker_owner(state.kv.get(letopis_core::pages::ME_OWNER_KEY));
    let old = marker_owner(root.before.as_ref());
    let (setting, left) = if steps == 1 {
        // Re-applying: the value being set is the undo row's before.
        (marker_owner(sel.before.as_ref()), old)
    } else {
        match &root.op {
            ChangeOp::SetOwner {
                owner: ItemRef::Existing(id),
                ..
            } => (old, Some(id.to_string())),
            _ => return Ok(()),
        }
    };
    if current != left && current != setting {
        return Err(StoreError::changed("the owner marker is neither side"));
    }
    Ok(())
}

/// The later standing `SetOwner` rows (A1e's definition, any item): rows of the
/// op, not of an undo run, later than `row` by `(at, id)`, not yet undone and not acted
/// on by this undo.
fn later_owner_standings(
    state: &State,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Vec<ChangeRecord> {
    state
        .log
        .iter()
        .filter(|r| {
            matches!(r.op, ChangeOp::SetOwner { .. })
                && r.undoes_change.is_none()
                && r.run_kind != RunKind::Undo
                && r.undone_at.is_none()
                && (r.at, r.id) > (row.at, row.id)
                && !acted.contains(&r.id)
        })
        .cloned()
        .collect()
}

/// The user item id a marker value names, `None` when there is no marker.
fn marker_owner(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|v| v.get("item"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// The newest row, by `(at, id)`.
fn newest(rows: &[ChangeRecord]) -> Option<&ChangeRecord> {
    rows.iter().max_by(|a, b| (a.at, a.id).cmp(&(b.at, b.id)))
}
