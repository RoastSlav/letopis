//! The per-field page writes of undo: what the row touched on its page, the
//! page's later standing changes and the write plan live in
//! [`letopis_core::change::revert`]; this is the Postgres side — the page's later
//! change rows from the log, the "came along with item changes" check and the one
//! page write path.

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeRecord, RunKind, revert},
    error::StoreError,
    ids::{ChangeId, PageId},
};
use sqlx::PgConnection;
use sqlx::types::Json;
use std::collections::HashSet;

use crate::captures::sensitivity_to_str;
use crate::error::{backend, db};
use crate::pages::load_page;
use crate::time::to_db;

use super::TargetRow;

/// Writes one page row field-wise: the current page with its touched keys
/// taken back (or re-applied), `version` current + 1, the sensitivity never lowered;
/// nothing when the row changes no key — it is still marked and mirrored.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing change touched the same key, when a
/// touched key holds a value the undo never left, or when the page is gone. Nothing
/// of the page is written then.
pub(crate) async fn write(
    tx: &mut PgConnection,
    root: &ChangeRecord,
    page: PageId,
    revert: bool,
    acted: &HashSet<ChangeId>,
    at: Timestamp,
) -> Result<(), StoreError> {
    let Some(current) = load_page(tx, page).await? else {
        return Err(StoreError::changed(format!("page {page} is gone since")));
    };
    let later = later_standings(tx, page, root, acted).await?;
    let written = revert::page_write(page, root, &current.state(), revert, &later, at)?;
    if let Some(written) = written {
        write_page_row(tx, page, &written).await?;
    }
    Ok(())
}

/// Whether the page row never blocks: a page row that came along with item
/// changes — its run also has a non-page row, or it is a retraction row an undo run
/// made, or an undo/redo row of either — keeps the newer page when the field-wise
/// write would be refused: pages are derived and the next refresh rebuilds them.
pub(crate) async fn never_blocks(
    tx: &mut PgConnection,
    root: &ChangeRecord,
) -> Result<bool, StoreError> {
    // A retraction row an undo run made: the undo run's own rows, not a mirror.
    if root.run_kind == RunKind::Undo && root.undoes_change.is_none() && root.page.is_some() {
        return Ok(true);
    }
    // Its run also has a non-page row.
    let has_other: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM change_log
         WHERE run_id = $1 AND op->>'op' <> 'update_page' AND op->>'op' <> 'create_page')",
    )
    .bind(root.run.0)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    Ok(has_other)
}

/// The page's later standing changes (A1e's definition by `page_id`): change
/// rows on the same page, not of an undo run, later than `root` by `(at, id)`, not yet
/// undone and not acted on by this undo.
async fn later_standings(
    tx: &mut PgConnection,
    page: PageId,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Result<Vec<ChangeRecord>, StoreError> {
    let acted: Vec<uuid::Uuid> = acted.iter().map(|id| id.0).collect();
    let rows = sqlx::query_as::<_, TargetRow>(
        "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                cl.undoes_change
         FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
         WHERE cl.page_id = $1
           AND cl.undoes_change IS NULL
           AND r.kind <> 'undo'
           AND cl.undone_at IS NULL
           AND (cl.at, cl.id) > ($2, $3)
           AND NOT (cl.id = ANY($4))",
    )
    .bind(page.0)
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

/// The one page write path of the undo: the touched keys, the version and the
/// updated time; the scope, the built-in kind and the created time travel with the
/// page, not the change.
async fn write_page_row(
    tx: &mut PgConnection,
    page: PageId,
    state: &letopis_core::pages::PageState,
) -> Result<(), StoreError> {
    let archived_by = state.archived_by.map(|by| by.as_str().to_string());
    sqlx::query(
        "UPDATE pages SET question = $2, sections = $3, sensitivity = $4, archived = $5, \
         archived_by = $6, refreshed_at = $7, version = $8, updated_at = $9 WHERE id = $1",
    )
    .bind(page.0)
    .bind(&state.question)
    .bind(Json(
        serde_json::to_value(&state.sections).map_err(backend)?,
    ))
    .bind(sensitivity_to_str(state.sensitivity))
    .bind(state.archived)
    .bind(archived_by)
    .bind(state.refreshed_at.map(to_db))
    .bind(i32::try_from(state.version).map_err(backend)?)
    .bind(to_db(state.updated_at))
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}
