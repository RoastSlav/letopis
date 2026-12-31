//! The per-field item writes of undo in the memory store: what the row
//! touched, the item's later standing changes and the write plan live in
//! [`letopis_core::change::revert`]; this is the memory side — the candidate rows from
//! the log and the one item write path ([`State::write_item`]). The page-side writes of
//! follow the same split: the replay and the write plan live in the core, this
//! is the memory side — the log scan and the one page write path.

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeOp, ChangeRecord, RunKind, revert},
    error::StoreError,
    ids::{ChangeId, ItemId, PageId},
    item::Item,
};
use std::collections::HashSet;

use super::State;

/// Writes one item row field-wise: the current item with its touched keys
/// taken back (or re-applied), `None` when the row changes no key — it is still marked
/// and mirrored. `acted` holds the change rows this undo acts on; `revert` is false for
/// a re-applied row.
pub(super) fn write(
    state: &mut State,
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
    let later = later_standings(state, id, row, acted);
    let write = revert::write(row, current, revert, &later, at)?;
    if let Some(item) = &write {
        state.write_item(item);
    }
    Ok(write)
}

/// The item's later standing changes: change rows on the same item, not of an
/// undo run, later than `row` by `(at, id)`, not yet undone and not acted on by this
/// undo.
fn later_standings(
    state: &State,
    item: ItemId,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Vec<ChangeRecord> {
    state
        .log
        .iter()
        .filter(|r| {
            r.item == Some(item)
                && r.undoes_change.is_none()
                && r.run_kind != RunKind::Undo
                && r.undone_at.is_none()
                && (r.at, r.id) > (row.at, row.id)
                && !acted.contains(&r.id)
        })
        .cloned()
        .collect()
}

/// Writes one page row field-wise: the current page with its touched keys
/// taken back (or re-applied), `version` current + 1, the sensitivity never lowered;
/// nothing when the row changes no key — it is still marked and mirrored.
///
/// # Errors
///
/// [`StoreError::Changed`] when a later standing change touched the same key, when a
/// touched key holds a value the undo never left, or when the page is gone — the
/// caller keeps the newer page for a row that never blocks. Nothing is written then.
pub(super) fn page_write(
    state: &mut State,
    root: &ChangeRecord,
    page: PageId,
    revert: bool,
    acted: &HashSet<ChangeId>,
    at: Timestamp,
) -> Result<(), StoreError> {
    let Some(current) = state.pages.get(&page).map(|page| page.state()) else {
        return Err(StoreError::changed(format!("page {page} is gone since")));
    };
    let later = later_page_standings(state, page, root, acted);
    let written = revert::page_write(page, root, &current, revert, &later, at)?;
    if let Some(written) = written {
        let page = state
            .pages
            .get_mut(&page)
            .ok_or_else(|| StoreError::Backend(format!("page {page} vanished mid-write")))?;
        page.question = written.question;
        page.sections = written.sections;
        page.sensitivity = written.sensitivity;
        page.archived = written.archived;
        page.archived_by = written.archived_by;
        page.refreshed_at = written.refreshed_at;
        page.version = written.version;
        page.updated_at = written.updated_at;
    }
    Ok(())
}

/// Whether the page row never blocks: a page row that came along with item
/// changes — its run also has a non-page row, or it is a retraction row an undo run
/// made, or an undo/redo row of either — keeps the newer page when the field-wise
/// write would be refused: pages are derived and the next refresh rebuilds them.
pub(super) fn page_row_never_blocks(state: &State, root: &ChangeRecord) -> bool {
    // A retraction row an undo run made: the undo run's own rows, not a mirror.
    if root.run_kind == RunKind::Undo && root.undoes_change.is_none() && root.page.is_some() {
        return true;
    }
    // Its run also has a non-page row.
    state.log.iter().any(|r| {
        r.run == root.run
            && !matches!(
                r.op,
                ChangeOp::UpdatePage { .. } | ChangeOp::CreatePage { .. }
            )
    })
}

/// The page's later standing changes (A1e's definition by `page_id`): change
/// rows on the same page, not of an undo run, later than `root` by `(at, id)`, not yet
/// undone and not acted on by this undo.
fn later_page_standings(
    state: &State,
    page: PageId,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
) -> Vec<ChangeRecord> {
    state
        .log
        .iter()
        .filter(|r| {
            r.page == Some(page)
                && r.undoes_change.is_none()
                && r.run_kind != RunKind::Undo
                && r.undone_at.is_none()
                && (r.at, r.id) > (row.at, row.id)
                && !acted.contains(&r.id)
        })
        .cloned()
        .collect()
}
