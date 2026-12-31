//! The per-field item writes of undo: what the row touched, the item's later
//! standing changes and the write plan live in [`letopis_core::change::revert`]; this is
//! the Postgres side — the candidate rows from the log and the one item write path
//! ([`update_item_row`]).

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeRecord, revert},
    error::StoreError,
    ids::{ChangeId, ItemId},
    item::Item,
};
use sqlx::PgConnection;
use std::collections::HashSet;

use crate::error::db;
use crate::items::update_item_row;
use crate::time::to_db;

use super::TargetRow;

/// Writes one item row field-wise: the current item with its touched keys
/// taken back (or re-applied), `None` when the row changes no key — it is still marked
/// and mirrored. `acted` holds the change rows this undo acts on; `revert` is false for
/// a re-applied row.
pub(crate) async fn write(
    tx: &mut PgConnection,
    row: &ChangeRecord,
    current: Option<&Item>,
    acted: &HashSet<ChangeId>,
    revert: bool,
    at: Timestamp,
) -> Result<Option<Item>, StoreError> {
    let Some(id) = row.item else {
        return Ok(None);
    };
    let Some(current) = current else {
        return Ok(None);
    };
    let later = later_standings(tx, id, row, acted).await?;
    let write = revert::write(row, current, revert, &later, at)?;
    if let Some(item) = &write {
        update_item_row(tx, item).await?;
    }
    Ok(write)
}

/// The item's later standing changes: change rows on the same item, not of an
/// undo run, later than `row` by `(at, id)`, not yet undone and not acted on by this
/// undo.
async fn later_standings(
    tx: &mut PgConnection,
    item: ItemId,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Result<Vec<ChangeRecord>, StoreError> {
    let acted: Vec<uuid::Uuid> = acted.iter().map(|id| id.0).collect();
    let rows = sqlx::query_as::<_, TargetRow>(
        "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                cl.undoes_change
         FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
         WHERE cl.item_id = $1
           AND cl.undoes_change IS NULL
           AND r.kind <> 'undo'
           AND cl.undone_at IS NULL
           AND (cl.at, cl.id) > ($2, $3)
           AND NOT (cl.id = ANY($4))",
    )
    .bind(item.0)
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
