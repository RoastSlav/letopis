//! The filing target's rows: every change row (`undoes_change` empty) with
//! `undone_at` empty of every automatic run of the filing run's capture — a check the
//! owner already undid is left alone, one they redid is taken. Newest first: by the
//! row's run `(at, id)`, then the row's own place in the log reversed — the log holds
//! a run's rows oldest first.

use jiff::Timestamp;
use letopis_core::{change::ChangeRecord, error::StoreError, ids::RunId};
use std::collections::{HashMap, HashSet};

use super::State;

/// The rows the filing undo takes, in processing order, or a Conflict when the filing
/// run is unknown or carries no capture: there is nothing its follow-ups can name.
pub(super) fn selected(state: &State, run: RunId) -> Result<Vec<ChangeRecord>, StoreError> {
    let capture = state
        .runs
        .iter()
        .find(|row| row.id == run)
        .and_then(|row| row.capture);
    let Some(capture) = capture else {
        return Err(StoreError::Conflict("nothing left to undo".into()));
    };
    let automatic: HashSet<RunId> = state
        .runs
        .iter()
        .filter(|row| row.capture == Some(capture) && row.kind.is_automatic())
        .map(|row| row.id)
        .collect();
    let runs_at: HashMap<RunId, (Timestamp, RunId)> = state
        .runs
        .iter()
        .map(|row| (row.id, (row.at, row.id)))
        .collect();
    let mut rows: Vec<(usize, ChangeRecord)> = state
        .log
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            automatic.contains(&row.run) && row.undoes_change.is_none() && row.undone_at.is_none()
        })
        .map(|(position, row)| (position, row.clone()))
        .collect();
    rows.sort_by(|(pa, a), (pb, b)| {
        runs_at
            .get(&b.run)
            .cmp(&runs_at.get(&a.run))
            .then(pb.cmp(pa))
    });
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}
