//! Standing pages: Letopis's own derived views. Reads live here; every write
//! travels through [`crate::knowledge::apply_set`] as a `page` run, logged with the
//! page's before-image and undoable like any change. The retraction hook — when
//! items behind a block die, the block goes in code, no model call — lives with the
//! apply, because only the apply knows what just died.
//!
//! A read returns the page's level worked out, not the one stored
//! ([`level`]); the writes keep the stored one, so an undo puts back what was there.

mod level;
mod write;

pub(crate) use write::*;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    change::{AppliedChange, ChangeOp, ChangeSet},
    error::StoreError,
    ids::{ItemId, PageId, RunId},
    item::ItemStatus,
    pages::{ArchiveBy, BuiltIn, KnowledgePage, PageScope, retract},
    ports::PageRead,
};
use sqlx::PgConnection;
use std::collections::HashSet;

use crate::captures::sensitivity_from_str;
use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, truncate};

/// A `pages` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct PageRow {
    id: uuid::Uuid,
    question: String,
    scope: serde_json::Value,
    built_in: Option<String>,
    sections: serde_json::Value,
    sensitivity: String,
    archived: bool,
    archived_by: Option<String>,
    refreshed_at: Option<chrono::DateTime<chrono::Utc>>,
    version: i32,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl PageRow {
    /// The domain type.
    fn into_page(self) -> Result<KnowledgePage, StoreError> {
        let built_in = match self.built_in.as_deref() {
            None => None,
            Some(name) => Some(BuiltIn::parse(name)?),
        };
        let archived_by = match self.archived_by.as_deref() {
            None => None,
            Some(name) => Some(ArchiveBy::parse(name)?),
        };
        Ok(KnowledgePage {
            id: PageId(self.id),
            question: self.question,
            scope: serde_json::from_value(self.scope).map_err(backend)?,
            built_in,
            sections: serde_json::from_value(self.sections).map_err(backend)?,
            sensitivity: sensitivity_from_str(&self.sensitivity)?,
            archived: self.archived,
            archived_by,
            refreshed_at: self.refreshed_at.map(from_db).transpose()?,
            version: u32::try_from(self.version).map_err(backend)?,
            created_at: from_db(self.created_at)?,
            updated_at: from_db(self.updated_at)?,
        })
    }
}

/// The columns every page read selects, in the order [`PageRow`] declares them. The
/// scope key is derived from the scope in code, never read back.
const PAGE_COLUMNS: &str = "id, question, scope, built_in, sections, sensitivity, \
     archived, archived_by, refreshed_at, version, created_at, updated_at";

#[async_trait]
impl PageRead for PgStore {
    /// One page, `None` when the id is unknown. The level is the read's
    /// ([`level`]).
    async fn page(&self, id: PageId) -> Result<Option<KnowledgePage>, StoreError> {
        let Some(row) = sqlx::query_as::<_, PageRow>(page_by_id())
            .bind(id.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
        else {
            return Ok(None);
        };
        let raised = level::raise(&self.pool, vec![row.into_page()?]).await?;
        Ok(raised.into_iter().next())
    }

    /// The page holding this scope, `None` when there is none: one page per scope, so
    /// a proposal whose scope overlaps an existing page extends it instead of adding
    /// a second one.
    async fn page_by_scope(&self, scope: &PageScope) -> Result<Option<KnowledgePage>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PAGE_COLUMNS} FROM pages WHERE scope_key = $1"
        ));
        let Some(row) = sqlx::query_as::<_, PageRow>(sql)
            .bind(scope.scope_key())
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
        else {
            return Ok(None);
        };
        let raised = level::raise(&self.pool, vec![row.into_page()?]).await?;
        Ok(raised.into_iter().next())
    }

    /// Every page, or only the live ones, newest update first. One extra query for the
    /// whole list, never one per page ([`level`]).
    async fn list_pages(&self, include_archived: bool) -> Result<Vec<KnowledgePage>, StoreError> {
        let rows = sqlx::query_as::<_, PageRow>(page_select(include_archived))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut out: Vec<KnowledgePage> = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_page()?);
        }
        level::raise(&self.pool, out).await
    }
}

/// The page's state as JSON for a before-image column.
pub(crate) fn state_json(page: &KnowledgePage) -> Result<serde_json::Value, StoreError> {
    serde_json::to_value(page.state()).map_err(backend)
}

/// The select with the columns every page read needs, for the two shapes the reads
/// take (live only, or all). `PAGE_COLUMNS` is a constant, so the strings are safe.
fn page_select(all: bool) -> sqlx::AssertSqlSafe<String> {
    let sql = format!(
        "SELECT {PAGE_COLUMNS} FROM pages {} ORDER BY updated_at DESC, id",
        if all { "" } else { "WHERE NOT archived" }
    );
    sqlx::AssertSqlSafe(sql)
}

/// The select of one page by id.
fn page_by_id() -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!("SELECT {PAGE_COLUMNS} FROM pages WHERE id = $1"))
}

/// The select of one page by id, with the row locked: the writers that read a page
/// to build their new state take it here (`PAGE_COLUMNS` is a constant, so the
/// strings are safe).
fn page_by_id_locked() -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!(
        "SELECT {PAGE_COLUMNS} FROM pages WHERE id = $1 FOR UPDATE"
    ))
}

/// Whether this set can retract page blocks at all: it names an item a `Remove`
/// drops or an `Update` marks removed or superseded. The retraction writes pages of
/// its own, so a writer that may retract takes every page row; the
/// candidates come from [`retraction_candidates`], the same list [`dead_items`] reads.
#[must_use]
pub(crate) fn may_retract(set: &ChangeSet) -> bool {
    !retraction_candidates(set).is_empty()
}

/// The items a set may kill: the `Remove` ids and the `Update` ids whose patch
/// marks them removed or superseded, sorted.
fn retraction_candidates(set: &ChangeSet) -> Vec<ItemId> {
    let mut candidates: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        match op {
            ChangeOp::Remove { id, .. } => candidates.push(*id),
            ChangeOp::Update { patch, id, .. } => {
                if matches!(
                    patch.status,
                    Some(ItemStatus::Removed) | Some(ItemStatus::Superseded)
                ) {
                    candidates.push(*id);
                }
            }
            _ => {}
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

/// The retraction hook: the items this run just removed or superseded, as the
/// current statuses say. Called inside the apply's transaction, after the operations.
///
/// # Errors
///
/// [`StoreError::Backend`] when a status read fails.
pub(crate) async fn dead_items(
    conn: &mut PgConnection,
    set: &ChangeSet,
) -> Result<HashSet<ItemId>, StoreError> {
    let candidates = retraction_candidates(set);
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    // One batched read instead of a status query per candidate: the same
    // rows — the candidates whose current status is removed or superseded.
    let wanted: Vec<uuid::Uuid> = candidates.iter().map(|id| id.0).collect();
    let rows = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT id FROM items WHERE id = ANY($1) AND status IN ('removed', 'superseded')",
    )
    .bind(&wanted)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    Ok(rows.into_iter().map(ItemId).collect())
}

/// The retraction pass: for every page, archived ones included, retract the blocks whose cited
/// items are in `dead` — a block whose every citation died goes, one citing dead items
/// beside live ones is flagged for the next refresh. The edits are logged as rows of
/// the same run (op indices after the set's own operations), so they are undone with
/// it. Appends to `changes`.
///
/// # Errors
///
/// [`StoreError::Backend`] when a page read or write fails.
pub(crate) async fn retract_pages(
    conn: &mut PgConnection,
    run: RunId,
    base_index: usize,
    dead: &HashSet<ItemId>,
    at: Timestamp,
    changes: &mut Vec<AppliedChange>,
) -> Result<(), StoreError> {
    if dead.is_empty() {
        return Ok(());
    }
    // every page row in id order, before any of them is written — the pages
    // come after the item locks, so a writer that holds one page and waits for the
    // rest cannot deadlock against one taking them the other way. The caller's set
    // lock usually holds these rows already; taking them here keeps the pass's own
    // order independent of who called it.
    crate::locks::lock_all_pages(conn).await?;
    // Archived pages too — a dead citation is a dead citation,
    // whatever the page's archive state.
    let rows = sqlx::query_as::<_, PageRow>(page_select(true))
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    // Only the pages this pass edits take an op index: the counter counts the rows
    // pushed, not every page walked (the set's own rows are already in `changes`).
    let mut pushed = 0;
    for row in rows.into_iter() {
        let page = row.into_page()?;
        let Some(edit) = retract(&page.sections, dead) else {
            continue;
        };
        let before = state_json(&page)?;
        let op = ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: edit.sections.clone(),
            sensitivity: page.sensitivity,
            archived: page.archived,
            refreshed_at: page.refreshed_at,
            reason: "the items a block was based on are gone".to_string(),
        };
        let mut updated = page;
        updated.sections = edit.sections;
        updated.version += 1;
        updated.updated_at = truncate(at)?;
        let op_index = base_index + pushed;
        let change = write_page_update(conn, run, op_index, &op, &updated, &before, at).await?;
        changes.push(change);
        pushed += 1;
    }
    Ok(())
}

/// Loads a page inside a transaction, `None` when it does not exist: the **stored**
/// level, as the writes and the undo need it.
pub(crate) async fn load_page(
    conn: &mut PgConnection,
    id: PageId,
) -> Result<Option<KnowledgePage>, StoreError> {
    let row = sqlx::query_as::<_, PageRow>(page_by_id())
        .bind(id.0)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)?;
    row.map(PageRow::into_page).transpose()
}

/// Loads a page inside a transaction and locks its row, `None` when it does not
/// exist: a writer that reads a page to build its new state holds the row while it
/// does, so two writers cannot both build on one version.
pub(crate) async fn load_page_locked(
    conn: &mut PgConnection,
    id: PageId,
) -> Result<Option<KnowledgePage>, StoreError> {
    let row = sqlx::query_as::<_, PageRow>(page_by_id_locked())
        .bind(id.0)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)?;
    row.map(PageRow::into_page).transpose()
}
