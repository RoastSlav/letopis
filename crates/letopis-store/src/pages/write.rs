//! The writes of a standing page: the insert and the update the apply makes, the
//! change-log row, and the undo's restore, delete and before-image reads. They keep
//! the page's **stored** level — the level a read works out is
//! [`super::level`], and an undo must put back what was there.

use jiff::Timestamp;
use letopis_core::{
    change::{AppliedChange, ChangeOp},
    error::StoreError,
    ids::{ChangeId, PageId, RunId},
    pages::{KnowledgePage, PageScope, PageState},
};
use sqlx::{PgConnection, types::Json};

use crate::captures::sensitivity_to_str;
use crate::error::{backend, db};
use crate::time::to_db;

/// The `archived_by` column value of a page.
fn archive_by_to_str(page: &KnowledgePage) -> Option<String> {
    page.archived_by.map(|by| by.as_str().to_string())
}

/// Inserts a page row. A second page on a scope the store already holds is a
/// [`StoreError::Conflict`] (the unique scope index, as the proposals dedupe): one
/// page per scope.
pub(crate) async fn insert_page(
    conn: &mut PgConnection,
    page: &KnowledgePage,
) -> Result<(), StoreError> {
    let built_in = page.built_in.map(|kind| kind.as_str().to_string());
    sqlx::query(
        "INSERT INTO pages (id, question, scope, scope_key, built_in, sections, sensitivity, \
         archived, archived_by, refreshed_at, version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(page.id.0)
    .bind(&page.question)
    .bind(Json(serde_json::to_value(&page.scope).map_err(backend)?))
    .bind(page.scope.scope_key())
    .bind(built_in)
    .bind(Json(serde_json::to_value(&page.sections).map_err(backend)?))
    .bind(sensitivity_to_str(page.sensitivity))
    .bind(page.archived)
    .bind(archive_by_to_str(page))
    .bind(page.refreshed_at.map(to_db))
    .bind(i32::try_from(page.version).map_err(backend)?)
    .bind(to_db(page.created_at))
    .bind(to_db(page.updated_at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// Writes a page's new state and logs the change with its before-image.
/// The before-image is the page as it was — question, scope, sections, sensitivity,
/// archive flag, refresh time and version — so undo puts it back whole. The row's
/// `op_index` keeps the undo order: a retraction undoes before the item operation
/// that caused it.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(crate) async fn write_page_update(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    op: &ChangeOp,
    page: &KnowledgePage,
    before: &serde_json::Value,
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    sqlx::query(
        "UPDATE pages SET question = $2, scope = $3, scope_key = $4, built_in = $5, \
         sections = $6, sensitivity = $7, archived = $8, archived_by = $9, refreshed_at = $10, \
         version = $11, updated_at = $12 WHERE id = $1",
    )
    .bind(page.id.0)
    .bind(&page.question)
    .bind(Json(serde_json::to_value(&page.scope).map_err(backend)?))
    .bind(page.scope.scope_key())
    .bind(page.built_in.map(|kind| kind.as_str().to_string()))
    .bind(Json(serde_json::to_value(&page.sections).map_err(backend)?))
    .bind(sensitivity_to_str(page.sensitivity))
    .bind(page.archived)
    .bind(archive_by_to_str(page))
    .bind(page.refreshed_at.map(to_db))
    .bind(i32::try_from(page.version).map_err(backend)?)
    .bind(to_db(page.updated_at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    let change = insert_page_log_row(conn, run, op_index, page.id, op, Some(before), at).await?;
    Ok(AppliedChange {
        change: Some(change),
        op_index,
        item: None,
    })
}

/// Appends one change-log row for a page operation and returns its id. `before` is
/// the page as it was before the operation (`None` for a create).
pub(crate) async fn insert_page_log_row(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    page: PageId,
    op: &ChangeOp,
    before: Option<&serde_json::Value>,
    at: Timestamp,
) -> Result<ChangeId, StoreError> {
    let id = ChangeId::new();
    sqlx::query(
        "INSERT INTO change_log (id, run_id, op_index, item_id, collection_id, page_id, op, \
         before, at) \
         VALUES ($1, $2, $3, NULL, NULL, $4, $5, $6, $7)",
    )
    .bind(id.0)
    .bind(run.0)
    .bind(i32::try_from(op_index).map_err(|_| backend("a change set cannot have that many ops"))?)
    .bind(page.0)
    .bind(serde_json::to_value(op).map_err(backend)?)
    .bind(before)
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(id)
}

/// The undo of a `CreatePage`: the page goes (the faithful reversal — undoing the undo
/// brings it back, the undo row's before-image holding it).
pub(crate) async fn delete_page(conn: &mut PgConnection, id: PageId) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM pages WHERE id = $1")
        .bind(id.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Restores a page from a before-image: the undo of a `UpdatePage` writes the state
/// back whole; the undo of an undo of a `CreatePage` puts a deleted page back. The
/// upsert covers both — the row is there or it isn't.
pub(crate) async fn restore_page(
    conn: &mut PgConnection,
    id: PageId,
    before: &serde_json::Value,
) -> Result<(), StoreError> {
    let state: PageState = serde_json::from_value(before.clone())
        .map_err(|e| backend(format!("page before-image: {e}")))?;
    let built_in = state.built_in.map(|kind| kind.as_str().to_string());
    let archived_by = state.archived_by.map(|by| by.as_str().to_string());
    sqlx::query(
        "INSERT INTO pages (id, question, scope, scope_key, built_in, sections, sensitivity, \
         archived, archived_by, refreshed_at, version, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
         ON CONFLICT (id) DO UPDATE SET question = $2, scope = $3, scope_key = $4, \
         built_in = $5, sections = $6, sensitivity = $7, archived = $8, archived_by = $9, \
         refreshed_at = $10, version = $11, updated_at = $13",
    )
    .bind(id.0)
    .bind(state.question)
    .bind(Json(serde_json::to_value(&state.scope).map_err(backend)?))
    .bind(state.scope.scope_key())
    .bind(built_in)
    .bind(Json(
        serde_json::to_value(&state.sections).map_err(backend)?,
    ))
    .bind(sensitivity_to_str(state.sensitivity))
    .bind(state.archived)
    .bind(archived_by)
    .bind(state.refreshed_at.map(to_db))
    .bind(i32::try_from(state.version).map_err(backend)?)
    .bind(to_db(state.created_at))
    .bind(to_db(state.updated_at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// The page's state as JSON for an undo row's before-image, `None` when the page is
/// already gone.
pub(crate) async fn page_state_json(
    conn: &mut PgConnection,
    id: PageId,
) -> Result<Option<serde_json::Value>, StoreError> {
    let state = super::load_page(conn, id).await?;
    match state {
        Some(page) => super::state_json(&page).map(Some),
        None => Ok(None),
    }
}

/// Whether another page already holds this scope: the unique scope index means
/// a re-applied `CreatePage` may find its scope taken by a page created meanwhile.
pub(crate) async fn scope_taken_by_other(
    conn: &mut PgConnection,
    id: PageId,
    scope: &PageScope,
) -> Result<bool, StoreError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pages WHERE scope_key = $1 AND id <> $2)")
        .bind(scope.scope_key())
        .bind(id.0)
        .fetch_one(&mut *conn)
        .await
        .map_err(db)
}
