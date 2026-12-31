//! The re-apply side of undo: undoing an undo. An undo row re-applies the
//! change row it undid — field-wise, only the keys the change touched — while
//! a run that only reverts keeps the arms in [`super`]. The order rule lives here too:
//! a run that re-applies rows runs them oldest first.

use letopis_core::{
    change::{ChangeOp, ChangeRecord, ItemRef, Relation},
    error::{LaterChange, StoreError},
    ids::{ChangeId, ItemId, PageId},
    pages::PageState,
};
use sqlx::PgConnection;
use std::collections::HashSet;

use crate::error::{backend, db};
use crate::items::relation_to_str;
use crate::time::to_db;

use super::{Act, TargetRow};

/// The order rule: a run that re-applies rows runs them oldest
/// first — creates before links, updates oldest first, the order that built them —
/// page rows included, so both stores replay a page's rows the same way; a run that
/// only reverts keeps the newest first the query gave.
pub(crate) fn order(acts: &mut [Act]) {
    if acts.iter().any(|act| act.steps == 1) {
        acts.reverse();
    }
}

/// Re-applies a link row: the link comes back live. A link another run added
/// meanwhile is already live and stays as it is — never a refusal.
pub(crate) async fn restore_link(
    tx: &mut PgConnection,
    from: ItemId,
    to: ItemId,
    relation: Relation,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE links SET removed_at = NULL
         WHERE from_id = $1 AND to_id = $2 AND relation = $3",
    )
    .bind(from.0)
    .bind(to.0)
    .bind(relation_to_str(relation))
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// Re-applies a `CreatePage` undo row: the page comes back from the undo row's
/// before-image. Refuses ([`StoreError::Changed`]) when the page exists or another page
/// holds its scope.
pub(crate) async fn restore_create_page(
    tx: &mut PgConnection,
    id: PageId,
    row: &ChangeRecord,
) -> Result<(), StoreError> {
    if crate::pages::load_page(tx, id).await?.is_some() {
        return Err(StoreError::changed(format!("page {id} exists since")));
    }
    let Some(before) = &row.before else {
        return Ok(());
    };
    let state: PageState = serde_json::from_value(before.clone())
        .map_err(|e| backend(format!("page before-image: {e}")))?;
    if crate::pages::scope_taken_by_other(tx, id, &state.scope).await? {
        return Err(StoreError::changed(format!(
            "the scope of page {id} is held since"
        )));
    }
    crate::pages::restore_page(tx, id, before).await
}

/// The marker checks, undo and redo alike: a later standing `SetOwner` change
/// blocks and names it, or a current marker that is neither side blocks. Replaces
/// world-changed check.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing `SetOwner` change stands or the current
/// marker holds a value the undo never left. Nothing of the whole undo is written then.
pub(crate) async fn refuse_owner_changed(
    tx: &mut PgConnection,
    act: &Act,
    acted: &HashSet<ChangeId>,
) -> Result<(), StoreError> {
    let root = &act.root;
    // Check 1: a later standing SetOwner change (A1e's definition, any item) blocks.
    let later = later_owner_standings(tx, root, acted).await?;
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
    let current = marker_owner(&crate::kv::get_tx(tx, letopis_core::pages::ME_OWNER_KEY).await?);
    let old = marker_owner(&root.before);
    let (setting, left) = if act.steps == 1 {
        // Re-applying: the value being set is the undo row's before.
        (marker_owner(&act.sel.before), old)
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
async fn later_owner_standings(
    tx: &mut PgConnection,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Result<Vec<ChangeRecord>, StoreError> {
    let acted: Vec<uuid::Uuid> = acted.iter().map(|id| id.0).collect();
    let rows = sqlx::query_as::<_, TargetRow>(
        "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                cl.undoes_change
         FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
         WHERE cl.op->>'op' = 'set_owner'
           AND cl.undoes_change IS NULL
           AND r.kind <> 'undo'
           AND cl.undone_at IS NULL
           AND (cl.at, cl.id) > ($1, $2)
           AND NOT (cl.id = ANY($3))",
    )
    .bind(to_db(row.at))
    .bind(row.id.0)
    .bind(&acted)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(row.into_record()?);
    }
    Ok(out)
}

/// The user item id a marker value names, `None` when there is no marker.
fn marker_owner(value: &Option<serde_json::Value>) -> Option<String> {
    value
        .as_ref()
        .and_then(|v| v.get("item"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// The newest row, by `(at, id)`.
fn newest(rows: &[ChangeRecord]) -> Option<&ChangeRecord> {
    rows.iter().max_by(|a, b| (a.at, a.id).cmp(&(b.at, b.id)))
}
