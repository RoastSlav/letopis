//! The checks that refuse a change set before it writes anything (R7: this part of
//! [`super`] is the guards; the apply itself is in [`super::apply_set`]).

use letopis_core::{
    change::{ChangeRecord, ChangeSet, FILING_UNDONE_CONFLICT, RunKind},
    error::StoreError,
    ids::PageId,
};

use super::State;

/// a `Check` or `Answer` set for a capture whose filing was undone is
/// refused — the user cancelled this message's work. Under the store's single lock
/// the log read below is the whole check; Postgres locks the capture here (its undo
/// takes the same lock), so the two cannot interleave. A capture with no filing rows
/// is not refused.
pub(super) fn refuse_undone_filing(state: &State, set: &ChangeSet) -> Result<(), StoreError> {
    if !matches!(set.run, RunKind::Check | RunKind::Answer) {
        return Ok(());
    }
    let Some(capture) = set.capture else {
        return Ok(());
    };
    let filings: Vec<&ChangeRecord> = state
        .log
        .iter()
        .filter(|row| row.capture == Some(capture) && row.run_kind == RunKind::Filing)
        .collect();
    if !filings.is_empty() && filings.iter().all(|row| row.undone_at.is_some()) {
        return Err(StoreError::Conflict(FILING_UNDONE_CONFLICT.into()));
    }
    Ok(())
}

/// the version check of `KnowledgeWrite::apply_if_unchanged` on state the
/// caller holds under the store's lock — a listed page that is gone is a `NotFound`,
/// one whose version moved is a `Conflict`, and the caller writes nothing either way.
pub(super) fn refuse_moved_pages(state: &State, pages: &[(PageId, u32)]) -> Result<(), StoreError> {
    for (id, version) in pages {
        match state.pages.get(id) {
            None => return Err(StoreError::NotFound(format!("page {id}"))),
            Some(page) if page.version != *version => {
                return Err(StoreError::Conflict(format!(
                    "page {id} changed since it was read"
                )));
            }
            Some(_) => {}
        }
    }
    Ok(())
}
