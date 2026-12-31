//! The lock order of an undo: after the capture locks and before any read
//! that decides what acts, the undo locks the change-log rows it selected and the
//! change rows they stand for, then the item rows its rows touch, then — when it
//! writes pages — every page row in id order: capture, log, items, pages,
//! each statement ordered by id. The rows are selected again after the log
//! locks, so the `undone_at` reads happen under them: a second undo of one run
//! waits here and then finds nothing left.

use letopis_core::{
    change::{ChangeOp, UndoTarget},
    error::StoreError,
    ids::{ChangeId, ItemId},
    proposal::op_targets,
};
use sqlx::PgConnection;
use std::collections::HashSet;

use crate::error::{backend, db};

use super::{TargetRow, filing, named_rows};

/// The rows the undo selects for its target, newest first — the undo's own query
/// per target shape. Called again after the log locks so the `undone_at` reads
/// happen under them.
pub(super) async fn selected_rows(
    tx: &mut PgConnection,
    target: &UndoTarget,
) -> Result<Vec<TargetRow>, StoreError> {
    match target {
        UndoTarget::Filing(run) => filing::rows(tx, *run).await,
        UndoTarget::Change(id) => named_rows(tx, " AND cl.id = ", id.0).await,
        UndoTarget::Run(run) => named_rows(tx, " AND cl.run_id = ", run.0).await,
    }
}

/// The undo's locks in order: the log rows the undo selects and the
/// change rows they stand for; a commit landing while the locks are taken can bring
/// new rows into the next select, so select and lock again, at most 5 times — a
/// select that still holds a row never locked is a Conflict, the log is moving
/// under us; then the item rows the rows touch. Returns the rows used for the
/// acts: every one of them locked, their `undone_at` read after the locks.
///
/// A later pass may lock a lower id than one already held: two such undos can then
/// take the rows in different orders, and Postgres ends one of them with an error
/// — nothing is half written. That is accepted; there is no retry.
pub(super) async fn lock_undo_rows(
    tx: &mut PgConnection,
    target: &UndoTarget,
) -> Result<Vec<TargetRow>, StoreError> {
    let mut rows = selected_rows(tx, target).await?;
    lock_rows_and_roots(tx, &rows).await?;
    let mut locked: HashSet<uuid::Uuid> = rows.iter().map(|row| row.id).collect();
    let mut settled = false;
    for _ in 0..5 {
        rows = selected_rows(tx, target).await?;
        let fresh: Vec<uuid::Uuid> = rows
            .iter()
            .map(|row| row.id)
            .filter(|id| !locked.contains(id))
            .collect();
        if fresh.is_empty() {
            settled = true;
            break;
        }
        lock_rows_and_roots_ids(tx, &fresh).await?;
        locked.extend(fresh);
    }
    if !settled {
        rows = selected_rows(tx, target).await?;
        if rows.iter().any(|row| !locked.contains(&row.id)) {
            return Err(StoreError::Conflict(
                "changed at the same time; try again".into(),
            ));
        }
    }
    lock_item_targets(tx, &rows).await?;
    // the pages come last, after the items. An undo that writes pages
    // takes every page row in one ordered statement here, before any arm acts — its
    // rows act newest first, which is not id order, so without this it would hold
    // one page and wait for another's.
    if rows.iter().any(writes_pages) {
        crate::locks::lock_all_pages(tx).await?;
    }
    Ok(rows)
}

/// Whether one row makes the undo write pages: it names a page of its own, or its op
/// is a `Create` — undoing one retracts the blocks citing the item, and so does a
/// redo row of one. Taking every page for the second case too locks more than that
/// write needs, which is harmless; a two-connection test cannot tell this lock from
/// the one in [`crate::pages::retract_pages`], which the same undo reaches anyway.
fn writes_pages(row: &TargetRow) -> bool {
    if row.page_id.is_some() {
        return true;
    }
    matches!(
        serde_json::from_value::<ChangeOp>(row.op.clone()),
        Ok(ChangeOp::Create { .. })
    )
}

/// Locks the selected rows and the change rows they stand for (the `undoes_change`
/// roots), in one ordered statement.
pub(super) async fn lock_rows_and_roots(
    tx: &mut PgConnection,
    rows: &[TargetRow],
) -> Result<(), StoreError> {
    let ids: Vec<uuid::Uuid> = rows.iter().map(|row| row.id).collect();
    lock_rows_and_roots_ids(tx, &ids).await
}

/// Locks the change-log rows in `ids` and the change rows they stand for (the
/// `undoes_change` roots), in one ordered statement. The walk to the roots is
/// read-only: it needs no lock of its own, the rows it names get locked with the
/// given ones.
pub(super) async fn lock_rows_and_roots_ids(
    tx: &mut PgConnection,
    ids: &[uuid::Uuid],
) -> Result<(), StoreError> {
    let mut all: Vec<ChangeId> = Vec::new();
    for id in ids {
        all.extend(roots_of(tx, *id).await?);
    }
    crate::locks::lock_log_rows(tx, &all).await
}

/// The row `id` and every change row it stands for: the `undoes_change` chain
/// walked read-only, a row the log does not hold ending the walk.
async fn roots_of(tx: &mut PgConnection, id: uuid::Uuid) -> Result<Vec<ChangeId>, StoreError> {
    let mut out = vec![ChangeId(id)];
    let mut current = undoes_change_of(tx, id).await?;
    while let Some(next) = current {
        out.push(ChangeId(next));
        current = undoes_change_of(tx, next).await?;
    }
    Ok(out)
}

/// One row's `undoes_change`, `None` when it stands for nothing or the row is gone.
async fn undoes_change_of(
    tx: &mut PgConnection,
    id: uuid::Uuid,
) -> Result<Option<uuid::Uuid>, StoreError> {
    sqlx::query_scalar::<_, Option<uuid::Uuid>>(
        "SELECT undoes_change FROM change_log WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)
    .map(|found| found.flatten())
}

/// Locks the item rows the undo will touch or reference, in one ordered statement:
/// for every row it takes, the op's targets, the row's own item, and the project
/// and person its before-image names. Before any arm acts.
pub(super) async fn lock_item_targets(
    tx: &mut PgConnection,
    rows: &[TargetRow],
) -> Result<(), StoreError> {
    let mut ids: Vec<ItemId> = Vec::new();
    for row in rows {
        let op: ChangeOp = serde_json::from_value(row.op.clone()).map_err(backend)?;
        ids.extend(op_targets(&op));
        if let Some(item) = row.item_id {
            ids.push(ItemId(item));
        }
        if let Some(before) = &row.before {
            for field in ["project", "person"] {
                if let Some(id) = before.get(field).and_then(serde_json::Value::as_str)
                    && let Ok(uuid) = uuid::Uuid::parse_str(id)
                {
                    ids.push(ItemId(uuid));
                }
            }
            // A created collection's before-image names its members: the
            // redo's `restore_collection` re-inserts them one by one, each taking
            // a foreign-key lock on the item row.
            if let Some(members) = before.get("members").and_then(serde_json::Value::as_array) {
                for member in members.iter().filter_map(serde_json::Value::as_str) {
                    if let Ok(uuid) = uuid::Uuid::parse_str(member) {
                        ids.push(ItemId(uuid));
                    }
                }
            }
        }
    }
    crate::locks::lock_items(tx, &ids).await
}
