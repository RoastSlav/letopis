//! Contract: what undo does to the evidence (captures) an item keeps. Real saved
//! captures; the assertion is `captures.contains` — the two stores order the captures
//! differently. The helpers live here; `newest_undo_row` comes from `super`, `one`/`update`
//! from `super::super`, the time constants and `FullStore` from the contract root.

use super::super::super::{FullStore, T1, T2, T3};
use super::super::{one, update};
use super::newest_undo_row;
use crate::fixtures::{create, ts};
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, ItemPatch, RunKind, UndoTarget};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{ItemKind, Sensitivity};

/// A real capture saved at `at`.
async fn capture(s: &impl FullStore, at: &str) -> CaptureId {
    let saved = s
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "evidence for the undo rule".into(),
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
        ItemPatch {
            body: Some(body.into()),
            ..Default::default()
        },
    )
}

/// Undoing an update run drops the evidence the run added: the capture comes off the item.
pub async fn undo_of_an_update_drops_the_evidence_the_run_added(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let c = capture(s, T1).await;
    let run = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update_body(id, "said at the clinic")],
        T1,
    )
    .await;
    assert!(s.item(id).await.unwrap().unwrap().captures.contains(&c));
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert!(
        !s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the evidence the run added comes off"
    );
}

/// The evidence stays while any run of that capture is still in effect: undo one of two
/// runs of it and it stays; undo the other and it comes off.
pub async fn evidence_stays_until_every_run_of_that_capture_is_undone(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Adjust the antenna", &[]).await;
    let c = capture(s, T1).await;
    let a = apply_captured(s, RunKind::Filing, c, vec![update_body(id, "one")], T1).await;
    let b = apply_captured(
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
        "the other run of the capture still stands"
    );
    s.undo(UndoTarget::Run(b.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert!(
        !s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "every run of the capture is undone"
    );
}

/// Evidence the log did not add stays: an item created from a capture keeps it when a later
/// update from the same capture is undone — the create attached it, the log has no say.
pub async fn undo_keeps_evidence_the_log_did_not_add(s: &impl FullStore) {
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
}

/// A later capture's evidence survives an earlier undo: the undo drops only the capture its
/// own row added.
pub async fn a_later_captures_evidence_survives_an_earlier_undo(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Adjust the antenna", &[]).await;
    let c1 = capture(s, T1).await;
    let c2 = capture(s, T2).await;
    let a = apply_captured(s, RunKind::Filing, c1, vec![update_body(id, "one")], T1).await;
    apply_captured(
        s,
        RunKind::Filing,
        c2,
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
    let item = s.item(id).await.unwrap().unwrap();
    assert!(item.captures.contains(&c2), "the later capture stays");
    assert!(
        !item.captures.contains(&c1),
        "the earlier one comes off with its run"
    );
}

/// Undoing the undo restores the evidence, and the next undo drops it again: the rule runs
/// on every revert and re-apply, in both directions.
pub async fn undoing_the_undo_restores_the_evidence_and_the_next_undo_drops_it(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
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
    assert!(!s.item(id).await.unwrap().unwrap().captures.contains(&c));
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the redo brings the evidence back"
    );
    s.undo(UndoTarget::Run(run.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert!(
        !s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the next undo drops it again"
    );
}

/// A redone run still counts as adding the evidence: two runs of one capture, the first
/// undone and redone, then the second undone — the capture stays attached.
pub async fn a_redone_run_still_counts_as_adding_the_evidence(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Adjust the antenna", &[]).await;
    let c = capture(s, T1).await;
    let a = apply_captured(s, RunKind::Filing, c, vec![update_body(id, "one")], T1).await;
    let b = apply_captured(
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
    assert!(s.item(id).await.unwrap().unwrap().captures.contains(&c));
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert!(s.item(id).await.unwrap().unwrap().captures.contains(&c));
    s.undo(UndoTarget::Run(b.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the redone run still counts as adding the evidence"
    );
}

/// Undoing a single Update with `UndoTarget::Change`: the evidence the run added goes, and
/// comes back with the redo — the rule runs on one row just as on a whole run.
pub async fn undo_of_a_single_update_takes_the_evidence_off_and_the_redo_restores_it(
    s: &impl FullStore,
) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let c = capture(s, T1).await;
    let run = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update_body(id, "said at the clinic")],
        T1,
    )
    .await;
    let r = run.changes[0].change.expect("an update writes a log row");
    assert!(s.item(id).await.unwrap().unwrap().captures.contains(&c));
    s.undo(UndoTarget::Change(r), ts(T2)).await.unwrap();
    assert!(
        !s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the evidence goes with the single change"
    );
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    assert!(
        s.item(id).await.unwrap().unwrap().captures.contains(&c),
        "the redo brings the evidence back"
    );
}
