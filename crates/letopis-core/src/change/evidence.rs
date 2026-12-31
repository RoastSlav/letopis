//! What the change log says about an item's evidence: a capture an update run
//! added stays attached while the log still holds a run of it in effect, and comes off when
//! none does. The rule is pure — both stores apply it after an undo, and restoring a
//! before-image never changes evidence by itself.

use crate::change::{ChangeOp, ChangeRecord, RunKind};
use crate::ids::{CaptureId, ItemId, RunId};
use crate::item::Item;

/// A change is in effect exactly when its own row's `undone_at` is empty.
pub fn in_effect(row: &ChangeRecord) -> bool {
    row.undone_at.is_none()
}

/// The evidence pairs a set of acted-on change rows decides: an `Update` row with an item
/// and a capture, deduplicated — the pairs the rule below is asked about after the undo.
pub fn evidence_pairs(rows: &[ChangeRecord]) -> Vec<(ItemId, CaptureId)> {
    let mut pairs: Vec<(ItemId, CaptureId)> = Vec::new();
    for row in rows {
        if !matches!(row.op, ChangeOp::Update { .. }) {
            continue;
        }
        if let (Some(item), Some(capture)) = (row.item, row.capture)
            && !pairs.contains(&(item, capture))
        {
            pairs.push((item, capture));
        }
    }
    pairs
}

/// What the log says about `capture` as evidence for the item `history` belongs to (one
/// item's `item_history`). The adding rows are the ones with `capture == Some(capture)`, no
/// undo run's, and op `Create` or `Update`. `None` — the log has no say, leave it — when
/// there are none, when any is a `Create`, or when every one's before-image already lists
/// the capture in `captures`. Otherwise `Some(any adding row is in effect)`: the capture
/// stays while at least one of its runs is.
pub fn evidence_standing(history: &[ChangeRecord], capture: CaptureId) -> Option<bool> {
    let adding: Vec<&ChangeRecord> = history
        .iter()
        .filter(|row| row.capture == Some(capture) && row.run_kind != RunKind::Undo)
        .filter(|row| matches!(row.op, ChangeOp::Create { .. } | ChangeOp::Update { .. }))
        .collect();
    if adding.is_empty() {
        return None;
    }
    if adding
        .iter()
        .any(|row| matches!(row.op, ChangeOp::Create { .. }))
    {
        return None;
    }
    let already_there = adding.iter().all(|row| {
        row.before
            .as_ref()
            .and_then(|before| serde_json::from_value::<Item>(before.clone()).ok())
            .is_some_and(|item| item.captures.contains(&capture))
    });
    if already_there {
        return None;
    }
    Some(adding.into_iter().any(in_effect))
}

/// One leftover evidence link: a (item, capture) pair still attached whose
/// every adding run is undone — the state an undo before left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftoverEvidence {
    /// The item holding the capture.
    pub item: ItemId,
    /// The capture left attached.
    pub capture: CaptureId,
    /// The latest run that added it, by `at`, then id.
    pub run: RunId,
}

/// The run of the latest adding row of `capture` in `history` — the adding rows are the
/// ones with `capture == Some(capture)`, no undo run's, and op `Create` or `Update`; the
/// latest by `at`, then id. `None` when the log has no adding row of it.
pub fn latest_adding_run(history: &[ChangeRecord], capture: CaptureId) -> Option<RunId> {
    history
        .iter()
        .filter(|row| row.capture == Some(capture) && row.run_kind != RunKind::Undo)
        .filter(|row| matches!(row.op, ChangeOp::Create { .. } | ChangeOp::Update { .. }))
        .max_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)))
        .map(|row| row.run)
}
