//! Undoing a change or a whole run in the memory store: the touched keys come
//! back field-wise, created items are removed again, links the run added are
//! dropped. Undoing an undo re-applies: the touched keys go forward again
//! (`revert`, `redo`).
//!
//! The row model: a change row `r` is reverted by marking `r.undone_at` and every
//! redo row of it; an undo row `u` (which undid `r`) is re-applied by clearing `r.undone_at`
//! and marking `u`; a redo row stands for its root and reverts the root. Every row the undo
//! writes names the row it undid in `undoes_change`, and a change is in effect exactly when
//! its own row's `undone_at` is empty.
//!
//! The steps one run walks live in `steps`: prepare, then one act per selected row —
//! pre-read, apply, record.

use jiff::Timestamp;
use letopis_core::change::{ChangeRecord, RunKind, UndoTarget, evidence_pairs};
use letopis_core::error::StoreError;
use letopis_core::ids::{ChangeId, RunId};
use std::collections::HashSet;

use super::evidence;
use super::pages;
use super::{MemoryStore, RunRow, State};

mod filing;
mod steps;

/// What one selected row resolved to: the row itself, its root change row and the
/// number of `undoes_change` steps between them.
pub(super) struct Act {
    /// The selected row: the row the undo was aimed at and the row not yet undone.
    pub(super) sel: ChangeRecord,
    /// The root change row the walk ends at — the row the undo acts for a redo row.
    pub(super) root: ChangeRecord,
    /// The `undoes_change` steps from the selected row to the root: 0 is a change row, 1 an
    /// undo row, 2 or more a redo row.
    pub(super) steps: usize,
}

impl Act {
    /// The row the arms act on: the selected row for a change row (0 steps) and an undo row
    /// (1 step, re-applied with what the undo row holds); the root change row for a redo row
    /// (2 or more steps, reverted with its own op and before-image).
    pub(super) fn arm(&self) -> &ChangeRecord {
        if self.steps <= 1 {
            &self.sel
        } else {
            &self.root
        }
    }

    /// The row the new log row names as undone: the selected row for a change row and an undo
    /// row, the root change row for a redo row.
    pub(super) fn undoes(&self) -> ChangeId {
        if self.steps <= 1 {
            self.sel.id
        } else {
            self.root.id
        }
    }

    /// Whether the undo acts on this row at all: a redo row stands for its root, and a root
    /// already in effect (`undone_at` set) is skipped.
    pub(super) fn acts(&self) -> bool {
        self.steps < 2 || self.root.undone_at.is_none()
    }
}

/// Undoes a change or a whole run, newest row first, and returns the rows it undid.
pub(super) async fn undo(
    store: &MemoryStore,
    target: UndoTarget,
    at: Timestamp,
) -> Result<Vec<ChangeRecord>, StoreError> {
    // the undo time is truncated once, so every written time — `updated_at`
    // included — reads back the same as the database would store it.
    let at = super::truncate(at)?;
    let mut guard = store.lock();
    let mut state: State = guard.clone();
    let acts = steps::prepare(&state, target)?;
    let collection_befores = steps::collection_befores(&state, &acts);
    // the change rows this undo acts on — a later standing change of one of
    // them is not a clash with another row of the same run.
    let acted: HashSet<ChangeId> = acts.iter().map(|act| act.root.id).collect();
    let mut ctx = steps::Ctx::new(RunId::new(), acted, collection_befores);
    for act in &acts {
        steps::act(&mut state, act, at, &mut ctx)?;
    }
    // an undo whose every row was a kept retraction writes nothing —
    // the answer is `Changed`, not an empty undo run. When other rows act as well,
    // the run stands.
    if ctx.written == 0 {
        return Err(StoreError::changed("the undo would change nothing"));
    }
    // The evidence rule: for every change row the undo reverted or re-applied, the log
    // decides whether the capture it added stays attached to the item.
    evidence::apply(&mut state, &evidence_pairs(&ctx.evidence_rows));
    // Retraction on undo: the items this undo just removed —
    // the undo of a create — take the blocks citing them with them, no model call. The
    // edits are logged as rows of this undo run, so undoing the undo restores them.
    pages::retract_pages(
        &mut state,
        ctx.undo_run,
        RunKind::Undo,
        None,
        0,
        &ctx.dead,
        at,
        &mut Vec::new(),
    )?;
    state.runs.push(RunRow {
        id: ctx.undo_run,
        kind: letopis_core::change::RunKind::Undo,
        capture: None,
        role: None,
        model: None,
        at,
    });
    *guard = state;
    Ok(ctx.undone)
}
