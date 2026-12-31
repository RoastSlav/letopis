//! The wake gate: free and deterministic — no model call. Since
//! the last *completed* dream run, was there new captures, review answers, corrections or
//! undone runs? None of them: a quiet night, logged and skipped.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::review::REVIEW_ANSWER_REASON;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, RunKind};
use letopis_core::ids::RunId;
use letopis_core::item::{Item, Provenance};
use serde::{Deserialize, Serialize};

/// The kv key of the last completed dream run's time (an ISO timestamp string).
pub const LAST_RUN_KEY: &str = "dream:last_run";
/// How many runs and captures the gate scans per night: a cap on the work, not a goal —
/// a busy night beyond the cap still wakes the gate.
const SCAN_LIMIT: u32 = 500;

/// What the gate counted since the last completed dream run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateCounts {
    /// New captures.
    pub captures: u32,
    /// Evening review answers: user rows carrying the review-answer reason.
    pub review_answers: u32,
    /// Corrections: user updates of `Extracted` items that are not review answers.
    pub corrections: u32,
    /// Undo runs since the watermark (an undo is its own run — the undone
    /// run may be older than the watermark).
    pub undone_runs: u32,
}

impl GateCounts {
    /// Whether anything at all happened: the night wakes.
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

/// Evaluates the gate. `Some(counts)` wakes the night; `None` is a quiet night.
/// A first run (no [`LAST_RUN_KEY`]) always wakes: there is history to look over, and
/// nothing says it is quiet yet.
///
/// # Errors
///
/// [`EngineError::Store`] when a store read fails; a corrupt [`LAST_RUN_KEY`] is logged
/// and read as a first run.
pub async fn evaluate(deps: &Deps) -> Result<Option<GateCounts>, EngineError> {
    let since = match deps.store.kv_get(LAST_RUN_KEY).await? {
        Some(value) => match value.as_str().and_then(|s| s.parse().ok()) {
            Some(at) => at,
            None => {
                tracing::warn!(
                    "dream:last_run is not a timestamp; reading the gate as a first run"
                );
                Timestamp::UNIX_EPOCH
            }
        },
        None => Timestamp::UNIX_EPOCH,
    };
    // By save time, not say time: a capture said before the watermark
    // but saved after it — a delayed voice note, a forward, an import — still counts.
    let captures = deps
        .store
        .captures_saved_since(since, SCAN_LIMIT)
        .await?
        .len()
        .try_into()
        .unwrap_or(u32::MAX);
    let mut review_answers = 0;
    let mut corrections = 0;
    let mut undone_runs = 0;
    let runs = deps.store.recent_runs(None, SCAN_LIMIT).await?;
    // The user runs in the window, newest first, read in one batched call: the
    // counts below are order-independent, and one read replaces one per run.
    let mut user_runs: Vec<RunId> = Vec::new();
    for run in runs.iter().filter(|run| run.at >= since) {
        // An undo is its own run: the undone run may be older than the
        // watermark, but the undo that reverts it happened since, and that is what
        // counts. Counting `run.undone` on the old run would miss it.
        if run.kind == RunKind::Undo {
            undone_runs += 1;
        }
        if run.kind == RunKind::User {
            user_runs.push(run.run);
        }
    }
    for record in deps.store.runs_changes(&user_runs).await? {
        let ChangeOp::Update { reason, .. } = &record.op else {
            continue;
        };
        if reason.starts_with(REVIEW_ANSWER_REASON) {
            review_answers += 1;
            continue;
        }
        // A correction: the user updated an item that was still extracted.
        let Some(before) = record.before.as_ref() else {
            continue;
        };
        let Ok(item) = serde_json::from_value::<Item>(before.clone()) else {
            continue;
        };
        if item.provenance == Provenance::Extracted {
            corrections += 1;
        }
    }
    let counts = GateCounts {
        captures,
        review_answers,
        corrections,
        undone_runs,
    };
    Ok(if counts.any() { Some(counts) } else { None })
}
