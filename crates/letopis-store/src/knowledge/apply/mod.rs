//! The body of [`KnowledgeWrite::apply`](letopis_core::ports::KnowledgeWrite::apply): every
//! operation of a change set in the caller's transaction. The per-operation steps live in
//! [`ops`] (items and collections) and [`page_ops`] (pages, the user marker, evidence).

use jiff::Timestamp;
use letopis_core::{
    change::{AppliedRun, ChangeSet, FILING_UNDONE_CONFLICT, RunKind},
    error::StoreError,
    ids::{CaptureId, PageId, RunId},
};
use sqlx::PgConnection;

use crate::error::db;
use crate::time::to_db;

mod ops;
mod page_ops;

use ops::OpState;

/// the filing-undone guard of [`apply_set`]: locks the capture
/// (`FOR NO KEY UPDATE` — `FOR UPDATE` would deadlock against the foreign-key lock
/// the run row takes), and when the capture has filing rows and none is in effect,
/// answers [`FILING_UNDONE_CONFLICT`]. A capture with no filing rows is not refused;
/// a missing capture row is left to the run row's foreign key.
async fn refuse_undone_filing(
    conn: &mut PgConnection,
    capture: CaptureId,
) -> Result<(), StoreError> {
    sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
        .bind(capture.0)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)?;
    let (filings, standing): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
                        WHERE r.capture_id = $1 AND r.kind = 'filing'),
               EXISTS(SELECT 1 FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
                        WHERE r.capture_id = $1 AND r.kind = 'filing' AND cl.undone_at IS NULL)",
    )
    .bind(capture.0)
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    if filings && !standing {
        return Err(StoreError::Conflict(FILING_UNDONE_CONFLICT.into()));
    }
    Ok(())
}

/// The body of `KnowledgeWrite::apply`, running inside the caller's transaction:
/// validates the set and records every operation in the change log with the item's
/// before-image. Nothing is written when any operation fails — the caller's
/// transaction rolls back. This lets `accept_proposal` apply a proposal's
/// change set in the same transaction as the decision. `pages` names the pages the
/// caller read and the versions they were at: the set locks them with the rest of
/// its pages and refuses when one moved.
pub(crate) async fn apply_set(
    conn: &mut PgConnection,
    set: ChangeSet,
    at: Timestamp,
    pages: &[(PageId, u32)],
) -> Result<AppliedRun, StoreError> {
    set.validate().map_err(StoreError::Invalid)?;
    // a Check or Answer set for a capture whose filing was undone is refused —
    // the user cancelled this message's work. The undo of the same capture takes the
    // same lock, so the two cannot interleave.
    if let Some(capture) = set.capture
        && matches!(set.run, RunKind::Check | RunKind::Answer)
    {
        refuse_undone_filing(conn, capture).await?;
    }
    // every item row this set touches or references, locked in one ordered
    // statement before any write — capture locks first (above), items after, the
    // order the undo takes them in too, so two writers cannot deadlock on rows
    // held in different orders.
    let ids = crate::locks::change_set_targets(conn, &set).await?;
    crate::locks::lock_items(conn, &ids).await?;
    // then the pages, in one ordered statement — the ones the caller
    // listed and the ones this set's `UpdatePage` ops name, or every page when the
    // set can retract blocks — and the listed versions checked. The pages come last:
    // capture, items, pages, everywhere.
    crate::locks::lock_pages_for_set(conn, &set, pages).await?;
    let run = RunId::new();
    sqlx::query(
        "INSERT INTO change_runs (id, kind, capture_id, role, model, at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(run.0)
    .bind(set.run.as_str())
    .bind(set.capture.map(|c| c.0))
    .bind(set.role.as_deref())
    .bind(set.model.as_deref())
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    let mut state = OpState::new(conn, run, &set, at);
    for (index, op) in set.ops.iter().enumerate() {
        state.apply_op(index, op).await?;
    }
    let OpState {
        conn,
        run,
        mut changes,
        ..
    } = state;
    // Retraction in code: when this run removed or superseded items, the blocks
    // citing them go with them — no model call, logged as rows of this same run, so
    // undoing the run restores them too.
    let dead = crate::pages::dead_items(conn, &set).await?;
    crate::pages::retract_pages(conn, run, set.ops.len(), &dead, at, &mut changes).await?;
    Ok(AppliedRun { run, changes })
}
