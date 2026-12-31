//! Contract: the evidence an undo before left behind. The seeding
//! steps are plain `pub` helpers both stores' test files use — the caller plants the
//! leftover after them, then asserts. The standing-source rule runs on both stores
//! through the contract macro, registered in the `knowledge` group.

use super::super::{FullStore, T1, T2, T3};
use super::{one, update};
use crate::fixtures::{create, ts};
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, RunKind, UndoTarget};
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{ItemKind, Sensitivity};

/// A real capture saved at `at`.
async fn capture(s: &impl FullStore, at: &str) -> CaptureId {
    let saved = s
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "leftover evidence for the repair".into(),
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
async fn apply_captured(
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

/// An update op changing `body` on `id`.
fn update_body(id: ItemId, body: &str) -> ChangeOp {
    update(
        id,
        letopis_core::change::ItemPatch {
            body: Some(body.into()),
            ..Default::default()
        },
    )
}

/// Seeds the state an undo before left behind: an item updated from a saved
/// capture, that run undone (the evidence rule detaches the capture), and the ids
/// back — the caller plants the capture attached again with no log row, then asserts.
pub async fn seed_undone_update(s: &impl FullStore, title: &str) -> (ItemId, CaptureId, RunId) {
    let id = one(s, ItemKind::Task, title, &[]).await;
    let c = capture(s, T1).await;
    let run = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update_body(id, "said at the clinic")],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert!(
        !s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the undo detaches the capture"
    );
    (id, c, run.run)
}

/// Seeds a pair two runs added with only the first undone: the capture stays attached
/// because the second run stands — not a leftover. Returns the item, the capture and
/// the first (undone) run's id.
pub async fn seed_half_undone_pair(s: &impl FullStore, title: &str) -> (ItemId, CaptureId, RunId) {
    let id = one(s, ItemKind::Task, title, &[]).await;
    let c = capture(s, T1).await;
    let a = apply_captured(s, RunKind::Filing, c, vec![update_body(id, "one")], T1).await;
    apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update(
            id,
            letopis_core::change::ItemPatch {
                waiting_on: Some(Some("money".into())),
                ..Default::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(a.run), ts(T3)).await.unwrap();
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the second run still stands"
    );
    (id, c, a.run)
}

/// A user run of `ops` at `at` — the repair's run shape.
async fn apply_user(s: &impl FullStore, ops: Vec<ChangeOp>, at: &str) -> AppliedRun {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    s.apply(set, ts(at)).await.unwrap()
}

/// The redo-of-repair sequence, after the caller planted the leftover:
/// the repair detaches it, undoing the repair attaches it, then the evidence stands
/// again — `redo` undoes the original run's undo row (the run stands again), otherwise
/// a new run updates the item from the same capture. Undoing the repair's undo must
/// keep it attached: it detaches only when the log still says no run stands.
pub async fn undo_of_the_repair_keeps_a_standing_source(
    s: &impl FullStore,
    item: ItemId,
    capture: CaptureId,
    redo: bool,
) {
    // The repair detaches the planted leftover.
    let repair = apply_user(
        s,
        vec![ChangeOp::DropEvidence {
            item,
            capture,
            reason: "leftover of an undone run".into(),
        }],
        "2026-12-08T13:00:00Z",
    )
    .await;
    assert!(
        !s.item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the repair detaches"
    );
    // Undoing the repair attaches it back; its undo row is the newest undo run's.
    s.undo(UndoTarget::Run(repair.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the undo of the repair attaches it back"
    );
    let undo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let repair_undo = s.run_changes(undo_run).await.unwrap().remove(0).id;
    // The evidence stands again.
    if redo {
        // The original run, redone: its undo row is the Update undo in the history.
        let original = s
            .item_history(item)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.run_kind == RunKind::Undo && matches!(row.op, ChangeOp::Update { .. }))
            .expect("the seed's undo row")
            .id;
        s.undo(UndoTarget::Change(original), ts("2026-12-08T15:00:00Z"))
            .await
            .unwrap();
    } else {
        // A new run updates the item from the same capture.
        apply_captured(
            s,
            RunKind::Filing,
            capture,
            vec![update_body(item, "said again")],
            "2026-12-08T15:00:00Z",
        )
        .await;
    }
    assert!(
        s.item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the evidence stands again"
    );
    // Undoing the repair's undo: its before-image says detached, but the log says a
    // run stands — the capture stays attached.
    s.undo(UndoTarget::Change(repair_undo), ts("2026-12-08T16:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "a standing source is not detached by the repair's undo"
    );
}

/// The log's "no say": a source a `Create` added has no adding rule
/// for — `leftover_evidence` lists nothing, a `DropEvidence` writes no row, and the
/// capture stays attached. A guard written as `!= Some(true)` instead of
/// `== Some(false)` would list and remove it; this test refuses that.
pub async fn the_log_has_no_say_for_a_create_added_source(s: &impl FullStore) {
    // Create the item from capture C, update it from C, undo the update.
    let c = capture(s, T1).await;
    let created = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![create(ItemKind::Task, "Call the dentist", &[])],
        T1,
    )
    .await;
    let id = created.created(0).expect("created");
    let run = apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(id, "again from the same capture")],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T3)).await.unwrap();
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the create attached it; the log has no say"
    );
    assert!(
        s.leftover_evidence().await.unwrap().is_empty(),
        "the log has no say: nothing is listed"
    );
    let applied = apply_user(
        s,
        vec![ChangeOp::DropEvidence {
            item: id,
            capture: c,
            reason: "leftover of an undone run".into(),
        }],
        "2026-12-08T14:00:00Z",
    )
    .await;
    assert!(
        applied.changes.iter().all(|change| change.change.is_none()),
        "the drop writes no row"
    );
    assert!(
        s.run_changes(applied.run).await.unwrap().is_empty(),
        "no log row at all"
    );
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the create-added source stays attached"
    );
}

/// A source a standing run added stays: a `DropEvidence` on it writes no row
/// and the capture stays attached.
pub async fn drop_evidence_leaves_a_standing_source_alone(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let c = capture(s, T1).await;
    apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update_body(id, "said at the clinic")],
        T1,
    )
    .await;
    assert!(s.item(id).await.unwrap().unwrap().captures.contains(&c));
    let before = s.recent_runs(None, 10).await.unwrap().len();
    let applied = super::super::apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::DropEvidence {
            item: id,
            capture: c,
            reason: "leftover of an undone run".into(),
        }],
        T2,
    )
    .await;
    assert!(
        applied.changes.iter().all(|change| change.change.is_none()),
        "a standing source writes no row"
    );
    assert!(
        s.run_changes(applied.run).await.unwrap().is_empty(),
        "a standing source writes no log row at all"
    );
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the standing source stays attached"
    );
    let after = s.recent_runs(None, 10).await.unwrap().len();
    assert_eq!(after, before + 1, "the run itself is logged, with no rows");
}
