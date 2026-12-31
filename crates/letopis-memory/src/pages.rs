//! Standing pages in the memory store: reads, and the write helpers the apply
//! and the undo share. Every change travels through the change log like any other
//! change; the retraction hook — when items behind a block die, the block goes
//! in code, no model call — lives with the apply, because only the apply knows what
//! just died.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    change::{AppliedChange, ChangeOp, ChangeRecord, ChangeSet, RunKind},
    error::StoreError,
    ids::{CaptureId, ChangeId, ItemId, PageId, RunId},
    item::ItemStatus,
    pages::{KnowledgePage, PageScope, retract},
    ports::PageRead,
};
use std::collections::HashSet;

use super::{MemoryStore, State};

#[async_trait]
impl PageRead for MemoryStore {
    /// One page, `None` when the id is unknown. The level is the read's
    /// ([`raise`]), never the stored one.
    async fn page(&self, id: PageId) -> Result<Option<KnowledgePage>, StoreError> {
        let state = self.lock();
        let page = state.pages.get(&id).cloned();
        Ok(raise(&state, page).into_iter().next())
    }

    /// The page holding this scope, `None` when there is none: one page per scope.
    async fn page_by_scope(&self, scope: &PageScope) -> Result<Option<KnowledgePage>, StoreError> {
        let state = self.lock();
        let key = scope.scope_key();
        let page = state
            .pages
            .values()
            .find(|page| page.scope.scope_key() == key)
            .cloned();
        Ok(raise(&state, page).into_iter().next())
    }

    /// Every page, or only the live ones, newest update first.
    async fn list_pages(&self, include_archived: bool) -> Result<Vec<KnowledgePage>, StoreError> {
        let state = self.lock();
        let mut out: Vec<KnowledgePage> = state
            .pages
            .values()
            .filter(|page| include_archived || !page.archived)
            .cloned()
            .collect();
        // Newest update first, the id breaking ties — the same order the Postgres store
        // gives, so the engine sees one shape.
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(raise(&state, out))
    }
}

/// The pages as a read hands them on: every page's `sensitivity` raised to
/// the strictest of the stored level, the scope's person or project and the current
/// levels of the items its sections cite. A raise and a lowering both show at once,
/// and an old row is right without a refresh. A removed item still counts — its name
/// may still be in the question — and only an id with no row counts as nothing. The
/// stored level is untouched: the undo puts back what was there.
fn raise(state: &State, pages: impl IntoIterator<Item = KnowledgePage>) -> Vec<KnowledgePage> {
    pages
        .into_iter()
        .map(|page| {
            let mut level = page.sensitivity;
            for id in page.named_items() {
                if let Some(item) = state.items.get(&id) {
                    level = level.stricter(item.sensitivity);
                }
            }
            KnowledgePage {
                sensitivity: level,
                ..page
            }
        })
        .collect()
}

/// Inserts a page. A second page on a scope the store already holds is a
/// [`StoreError::Conflict`], like the Postgres unique index.
pub(super) fn insert(state: &mut State, page: &KnowledgePage) -> Result<(), StoreError> {
    let key = page.scope.scope_key();
    if state.pages.values().any(|p| p.scope.scope_key() == key) {
        return Err(StoreError::Conflict(format!(
            "a page already exists on the scope {key}"
        )));
    }
    state.pages.insert(page.id, page.clone());
    Ok(())
}

/// The page's state as JSON, for a before-image column.
pub(super) fn state_json(page: &KnowledgePage) -> Result<serde_json::Value, StoreError> {
    serde_json::to_value(page.state())
        .map_err(|e| StoreError::Backend(format!("serialize page state: {e}")))
}

/// Deletes the page (the undo of a `CreatePage`: the faithful reversal — undoing the
/// undo brings it back from the undo row's before-image).
pub(super) fn delete(state: &mut State, id: PageId) {
    state.pages.remove(&id);
}

/// Restores a page from a before-image: the undo of a `UpdatePage` writes the state
/// back whole; the undo of an undo of a `CreatePage` puts a deleted page back. The
/// insert-or-overwrite covers both.
pub(super) fn restore(
    state: &mut State,
    id: PageId,
    before: &serde_json::Value,
) -> Result<(), StoreError> {
    let restored: letopis_core::pages::PageState = serde_json::from_value(before.clone())
        .map_err(|e| StoreError::Backend(format!("page before-image: {e}")))?;
    state.pages.insert(
        id,
        letopis_core::pages::KnowledgePage {
            id,
            question: restored.question,
            scope: restored.scope,
            built_in: restored.built_in,
            sections: restored.sections,
            sensitivity: restored.sensitivity,
            archived: restored.archived,
            archived_by: restored.archived_by,
            refreshed_at: restored.refreshed_at,
            version: restored.version,
            created_at: restored.created_at,
            updated_at: restored.updated_at,
        },
    );
    Ok(())
}

/// The page's state as JSON for an undo row's before-image, `None` when it is gone.
pub(super) fn state_json_of(state: &State, id: PageId) -> Option<serde_json::Value> {
    state.pages.get(&id).and_then(|page| state_json(page).ok())
}

/// Whether another page already holds this scope: one page per scope, as the
/// Postgres unique index means.
pub(super) fn scope_taken_by_other(state: &State, id: PageId, scope: &PageScope) -> bool {
    let key = scope.scope_key();
    state
        .pages
        .values()
        .any(|p| p.id != id && p.scope.scope_key() == key)
}

/// Appends one change-log row for a page operation and returns it.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(super) fn push_page_row(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    page: PageId,
    op: ChangeOp,
    before: Option<serde_json::Value>,
    at: Timestamp,
) -> ChangeRecord {
    let row = ChangeRecord {
        id: ChangeId::new(),
        run,
        run_kind: set.run,
        capture: set.capture,
        item: None,
        collection: None,
        page: Some(page),
        op,
        before,
        at,
        undone_at: None,
        undoes_change: None,
    };
    state.log.push(row.clone());
    row
}

/// The items this run just removed or superseded, as the current statuses say: the
/// retraction hook's input.
pub(super) fn dead_items(state: &State, set: &ChangeSet) -> HashSet<ItemId> {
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
        .into_iter()
        .filter(|id| {
            matches!(
                state.items.get(id).map(|item| item.status),
                Some(ItemStatus::Removed) | Some(ItemStatus::Superseded)
            )
        })
        .collect()
}

/// The retraction pass: for every page, archived ones included, retract the blocks whose cited
/// items are in `dead` — a block whose every citation died goes, one citing dead items
/// beside live ones is flagged for the next refresh. The edits are logged as rows of
/// the run named (the apply's own run, or the undo run when the undo removed the items)
/// with op indices after that run's own operations, so they are undone with it.
/// Appends to `changes`.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(super) fn retract_pages(
    state: &mut State,
    run: RunId,
    run_kind: RunKind,
    capture: Option<CaptureId>,
    base_index: usize,
    dead: &HashSet<ItemId>,
    at: Timestamp,
    changes: &mut Vec<AppliedChange>,
) -> Result<(), StoreError> {
    if dead.is_empty() {
        return Ok(());
    }
    // Ordered like the Postgres read: newest update first, the id breaking ties.
    // Archived pages too: a dead citation is retracted whatever
    // the page's archive state.
    let mut ordered: Vec<PageId> = state.pages.values().map(|page| page.id).collect();
    ordered.sort_by(|a, b| {
        let page_a = &state.pages[a];
        let page_b = &state.pages[b];
        page_b
            .updated_at
            .cmp(&page_a.updated_at)
            .then_with(|| a.cmp(b))
    });
    // Only the pages this pass edits take an op index: the counter counts the rows
    // pushed, not every page walked (the set's own rows are already in `changes`).
    let mut pushed = 0;
    for id in ordered.into_iter() {
        let Some(edit) = retract(&state.pages[&id].sections, dead) else {
            continue;
        };
        let before = state_json(&state.pages[&id])?;
        let op = ChangeOp::UpdatePage {
            id,
            question: None,
            sections: edit.sections.clone(),
            sensitivity: state.pages[&id].sensitivity,
            archived: state.pages[&id].archived,
            refreshed_at: state.pages[&id].refreshed_at,
            reason: "the items a block was based on are gone".to_string(),
        };
        let page = state
            .pages
            .get_mut(&id)
            .ok_or_else(|| StoreError::Backend(format!("page {id} vanished mid-retraction")))?;
        page.sections = edit.sections;
        page.version += 1;
        page.updated_at = at;
        let op_index = base_index + pushed;
        // The row is pushed directly, not through `push_page_row`: the run it belongs to
        // is the apply's set or the undo run, and the undo run has no set.
        let row = ChangeRecord {
            id: ChangeId::new(),
            run,
            run_kind,
            capture,
            item: None,
            collection: None,
            page: Some(id),
            op,
            before: Some(before),
            at,
            undone_at: None,
            undoes_change: None,
        };
        state.log.push(row.clone());
        changes.push(AppliedChange {
            change: Some(row.id),
            op_index,
            item: None,
        });
        pushed += 1;
    }
    Ok(())
}

/// The retraction hook of an applied set: the items it removed or superseded,
/// and the blocks citing them. One line for the apply path; the undo path calls
/// [`retract_pages`] itself with the undo run.
pub(super) fn retract_dead(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    at: Timestamp,
    changes: &mut Vec<AppliedChange>,
) -> Result<(), StoreError> {
    let dead = dead_items(state, set);
    retract_pages(
        state,
        run,
        set.run,
        set.capture,
        set.ops.len(),
        &dead,
        at,
        changes,
    )
}
