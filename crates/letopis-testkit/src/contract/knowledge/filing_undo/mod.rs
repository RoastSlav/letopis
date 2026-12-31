//! Contract: the filing undo — one undo takes the filing and every automatic
//! run of its capture in one undo run, newest first; undoing that undo brings it all
//! back. The same result on both stores, registered in the `knowledge` group. Split
//! under R7: the shared setup lives here, `basics` the plain undo tests, `checks` the
//! kind filter, the blocks and the rows left in effect.

use super::super::FullStore;
use super::update;
use crate::fixtures::ts;
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::Sensitivity;

mod basics;
mod checks;
pub use basics::*;
pub use checks::*;

/// A real capture saved at `at`.
pub(super) async fn capture(s: &impl FullStore, at: &str) -> CaptureId {
    let saved = s
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "a filing the check fixed".into(),
                files: Vec::new(),
                said_at: ts(at),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            ts(at),
        )
        .await
        .unwrap();
    saved.id
}

/// A run of `run` carrying `capture`, applied at `at`.
pub(super) async fn apply_captured(
    s: &impl FullStore,
    run: RunKind,
    capture: CaptureId,
    ops: Vec<ChangeOp>,
    at: &str,
) -> AppliedRun {
    let set = ChangeSet {
        run,
        capture: Some(capture),
        ops,
        role: None,
        model: None,
    };
    s.apply(set, ts(at)).await.unwrap()
}

/// Update `id`'s body to `body`.
pub(super) fn update_body(id: ItemId, body: &str) -> ChangeOp {
    update(
        id,
        ItemPatch {
            body: Some(body.into()),
            ..Default::default()
        },
    )
}

/// Update `id`'s title to `title`.
pub(super) fn update_title(id: ItemId, title: &str) -> ChangeOp {
    update(
        id,
        ItemPatch {
            title: Some(title.into()),
            ..Default::default()
        },
    )
}

/// Remove `id`.
pub(super) fn remove(id: ItemId) -> ChangeOp {
    ChangeOp::Remove {
        id,
        reason: "duplicate".into(),
    }
}

/// The newest undo run's id.
pub(super) async fn newest_undo_run(s: &impl FullStore) -> RunId {
    s.recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run
}
