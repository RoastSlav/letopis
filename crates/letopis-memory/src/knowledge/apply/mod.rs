//! The body of [`KnowledgeWrite::apply`](letopis_core::ports::KnowledgeWrite::apply): every
//! operation of a change set on state the caller owns. The per-operation steps live in
//! [`ops`] (items and collections) and [`page_ops`] (pages, the user marker, evidence).

use jiff::Timestamp;
use letopis_core::change::{AppliedRun, ChangeSet};
use letopis_core::error::StoreError;
use letopis_core::ids::RunId;

use crate::{RunRow, State, truncate};

mod ops;
mod page_ops;

use ops::OpState;

use super::guards::refuse_undone_filing;

/// The body of `KnowledgeWrite::apply`, on state the caller owns: validates
/// the set and records every operation in the change log with the item's
/// before-image. Nothing is written when any operation fails — the caller keeps
/// its own state. This lets `accept_proposal` apply a proposal's change
/// set under the same lock as the decision.
pub(crate) fn apply_set(
    state: &mut State,
    set: ChangeSet,
    at: Timestamp,
) -> Result<AppliedRun, StoreError> {
    // the apply time is truncated once, so every written time —
    // `updated_at`, `created_at`, `dormant_since` and the log's times included —
    // reads back the same as the database would store it; the undo does the same.
    let at = truncate(at)?;
    set.validate()?;
    refuse_undone_filing(state, &set)?;
    let run = RunId::new();
    // Copied out before the set is borrowed by the ops below; the run row carries
    // the same values the set holds.
    let (role, model) = (set.role.clone(), set.model.clone());
    let mut ops = OpState::new(state, run, &set, at);
    for (index, op) in set.ops.iter().enumerate() {
        ops.apply_op(index, op)?;
    }
    let (state, run, mut changes) = ops.into_parts();
    // Retraction in code: when this run removed or superseded items, the blocks
    // citing them go with them — no model call, logged as rows of this same run, so
    // undoing the run restores them too.
    crate::pages::retract_dead(state, run, &set, at, &mut changes)?;

    state.runs.push(RunRow {
        id: run,
        kind: set.run,
        capture: set.capture,
        role,
        model,
        at,
    });
    Ok(AppliedRun { run, changes })
}
