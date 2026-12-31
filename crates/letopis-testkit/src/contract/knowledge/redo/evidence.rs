//! Contract: the evidence the redo ignores: captures alone between the undo
//! and the redo are no change, and the evidence follows its own rule. Registered in the
//! `knowledge` group through [`super`].

use super::super::super::{FullStore, T1, T2, T3};
use super::super::update;
use super::{apply_create, newest_undo_row};
use crate::fixtures::ts;
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{
    AppliedRun, ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget,
};
use letopis_core::ids::CaptureId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};

/// A real capture saved at `at` — seeding shape.
async fn saved_capture(s: &impl FullStore, at: &str) -> CaptureId {
    let saved = s
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "evidence for the redo".into(),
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

/// A run carrying `capture`, applied at `at`.
async fn apply_captured(
    s: &impl FullStore,
    capture: CaptureId,
    ops: Vec<ChangeOp>,
    at: &str,
) -> AppliedRun {
    let set = ChangeSet {
        run: RunKind::User,
        capture: Some(capture),
        ops,
        role: None,
        model: None,
    };
    s.apply(set, ts(at)).await.unwrap()
}

/// Evidence alone is no change: between the undo and the redo only the item's
/// captures differ — a captured run attaches a capture at the undo's own time with a
/// patch naming the status the item already has, so body, status and `updated_at` stay
/// what the undo left — the redo succeeds and the evidence follows its own rule: the
/// create row has no say, so the capture stays attached.
pub async fn evidence_alone_is_no_change_for_a_redo(s: &impl FullStore) {
    let applied = apply_create(
        s,
        ItemDraft::new(ItemKind::Task, "Buy a telescope"),
        RunKind::Filing,
        T1,
    )
    .await;
    let item = applied.created(0).expect("created");
    // Undo: the item is removed at T2.
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    // Between undo and redo: a captured run attaches a capture at the undo's own time,
    // with a patch naming the status the item already has — nothing about the item
    // changes, only the captures differ from what the undo left.
    let c = saved_capture(s, T2).await;
    apply_captured(
        s,
        c,
        vec![update(
            item,
            ItemPatch {
                status: Some(ItemStatus::Removed),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    let with_capture = s.item(item).await.unwrap().unwrap();
    assert!(
        with_capture.captures.contains(&c),
        "the capture is attached"
    );
    assert_eq!(
        with_capture.status,
        ItemStatus::Removed,
        "nothing else about the item changed"
    );
    // Redo the undo row: the captures alone differ — the redo succeeds.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let redone = s.item(item).await.unwrap().unwrap();
    assert_ne!(redone.status, ItemStatus::Removed, "the item is back");
    assert!(
        redone.captures.contains(&c),
        "the evidence follows its rule: the capture stays attached"
    );
}

/// Evidence detached with the undo stays out of the redo's way (nit): the
/// captured run's update attaches the capture, the undo takes it off with the evidence
/// rule — the undo row's before-image holds the item with it — and the redo still
/// succeeds, captures alone being no change; the evidence then follows its rule: the run
/// is in effect again, so the capture is attached again.
pub async fn evidence_detached_with_the_undo_stays_out_of_the_redo_check(s: &impl FullStore) {
    let applied = apply_create(
        s,
        ItemDraft::new(ItemKind::Task, "Buy a telescope"),
        RunKind::Filing,
        T1,
    )
    .await;
    let item = applied.created(0).expect("created");
    // A captured run updates the item: the capture attaches.
    let c = saved_capture(s, T2).await;
    let captured = apply_captured(
        s,
        c,
        vec![update(
            item,
            ItemPatch {
                body: Some("the seller ships on Friday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    let updated = s.item(item).await.unwrap().unwrap();
    assert!(updated.captures.contains(&c), "the capture is attached");
    // Undo the captured run: the body reverts and the evidence rule takes the
    // capture off — the undo row's before-image holds the item with it.
    s.undo(UndoTarget::Run(captured.run), ts(T3)).await.unwrap();
    let undone = s.item(item).await.unwrap().unwrap();
    assert!(
        !undone.captures.contains(&c),
        "the evidence rule took the capture off"
    );
    assert_eq!(undone.body, "", "the body reverted");
    // Redo the undo row: the captures alone differ from the before-image — the
    // redo succeeds, and the evidence follows its rule: the run is in effect
    // again, so the capture is attached again.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let redone = s.item(item).await.unwrap().unwrap();
    assert_eq!(
        redone.body, "the seller ships on Friday",
        "the update is back"
    );
    assert!(
        redone.captures.contains(&c),
        "the evidence follows its rule: attached again"
    );
}
