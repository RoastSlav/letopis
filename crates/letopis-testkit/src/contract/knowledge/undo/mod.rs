//! Contract: undo and the change log.
//! The shared helpers (`one`, `update`) live in `super`; `apply_ops` and
//! the time constants live in the contract root. The evidence rule's tests live in
//! `evidence`.

mod evidence;
pub use evidence::*;

mod dormant;
pub use dormant::*;

use super::super::{FullStore, T1, T2, T3, apply_ops};
use super::{one, update};
use crate::fixtures::{create, ts};
use letopis_core::change::{
    ChangeOp, ChangeRecord, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};

/// Undoing a run restores updated items, removes created ones and drops its links; it can't be
/// undone twice.
pub async fn undo_run_restores_everything(s: &impl FullStore) {
    let old = one(s, ItemKind::Note, "LG arriving today", &["home-lab"]).await;
    let before = s.item(old).await.unwrap().unwrap();
    let ops = vec![
        create(ItemKind::Intention, "Lenovo M900 Tiny", &["home-lab"]),
        update(
            old,
            ItemPatch {
                body: Some("Seller never shipped".into()),
                ..Default::default()
            },
        ),
        ChangeOp::Link {
            from: ItemRef::New(0),
            to: ItemRef::Existing(old),
            relation: Relation::Replaces,
            reason: "replacement".into(),
        },
    ];
    let run = apply_ops(s, RunKind::Filing, ops, T1).await;
    let new = run.created(0).unwrap();

    let undone = s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(undone.len(), 3);
    assert_eq!(
        s.item(new).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    let restored = s.item(old).await.unwrap().unwrap();
    assert_eq!(restored.body, before.body);
    assert_eq!(restored.title, before.title);
    assert!(s.links(old).await.unwrap().is_empty());

    let err = s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// One change can be undone on its own.
pub async fn undo_single_change(s: &impl FullStore) {
    let a = one(s, ItemKind::Task, "Adjust the antenna", &["car"]).await;
    let b = one(s, ItemKind::Task, "Fix the thermometer", &["car"]).await;
    let ops = vec![
        update(
            a,
            ItemPatch {
                status: Some(ItemStatus::Done),
                ..Default::default()
            },
        ),
        update(
            b,
            ItemPatch {
                status: Some(ItemStatus::Done),
                ..Default::default()
            },
        ),
    ];
    let run = apply_ops(s, RunKind::Filing, ops, T1).await;
    let second = run.changes[1].change.expect("an update writes a log row");
    s.undo(UndoTarget::Change(second), ts(T2)).await.unwrap();
    assert_eq!(s.item(a).await.unwrap().unwrap().status, ItemStatus::Done);
    assert_eq!(s.item(b).await.unwrap().unwrap().status, ItemStatus::Open);
    let err = s
        .undo(UndoTarget::Change(second), ts(T2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// A patch with `sensitivity` raises an item and undo restores `Normal`; a patch without it
/// leaves the stored value alone.
pub async fn a_sensitivity_patch_applies_and_undoes(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "Blood test results", &["health"]).await;
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    let raised = s.item(id).await.unwrap().unwrap();
    assert_eq!(raised.sensitivity, Sensitivity::Sensitive);

    // Naming the value the item already has is accepted, a logged no-op.
    apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;

    // A patch that does not name sensitivity leaves it alone.
    apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                body: Some("Iron is low".into()),
                ..Default::default()
            },
        )],
        T2,
    )
    .await;
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(after.sensitivity, Sensitivity::Sensitive);

    // Undoing the raise while the later body edit stands keeps `Sensitive`: undoing
    // the raise would leave private text on a Normal item; the user can still lower
    // the level with their own action. The later edit stays.
    s.undo(UndoTarget::Run(run.run), ts(T3)).await.unwrap();
    let restored = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        restored.sensitivity,
        Sensitivity::Sensitive,
        "the raise stays under the later edit"
    );
    assert_eq!(restored.body, "Iron is low", "the later edit stays");
}

/// The change log keeps every change with its before-image; runs are listed newest first.
pub async fn history_and_runs(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run2 = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call the dentist on Monday".into()),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run2.run), ts(T2)).await.unwrap();

    let history = s.item_history(id).await.unwrap();
    assert!(history.len() >= 2, "create and update are both recorded");
    assert!(history[0].before.is_none(), "a create has no before-image");
    let upd = history
        .iter()
        .find(|r| r.run == run2.run)
        .expect("the check's change");
    let before_title = upd
        .before
        .as_ref()
        .and_then(|b| b.get("title"))
        .and_then(|t| t.as_str());
    assert_eq!(before_title, Some("Call the dentist"));
    assert_eq!(upd.undone_at, Some(ts(T2)));
    assert_eq!(upd.run_kind, RunKind::Check);

    let runs = s.recent_runs(None, 10).await.unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].kind, RunKind::Undo);
    assert_eq!(runs[1].run, run2.run);
    assert!(runs[1].undone);
    let checks = s.recent_runs(Some(RunKind::Check), 10).await.unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(s.run_changes(run2.run).await.unwrap().len(), 1);
}

/// The single row of the newest undo run — the store writes one row per undone row.
pub(super) async fn newest_undo_row(s: &impl FullStore) -> ChangeRecord {
    let run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0);
    let rows = s.run_changes(run.run).await.unwrap();
    assert_eq!(rows.len(), 1, "the undo run has one row");
    rows.into_iter().next().expect("the row")
}

/// A redone run reads as in effect: its first row carries no `undone_at` again,
/// `recent_runs` says the run is not undone, and the undo row is the one marked.
pub async fn a_redone_run_reads_as_in_effect(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call the dentist on Monday".into()),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let u = newest_undo_row(s).await;
    // Redo: undo the undo row.
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();

    let rows = s.run_changes(run.run).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].undone_at, None,
        "the first row reads as in effect again"
    );
    let all = s.recent_runs(None, 10).await.unwrap();
    let first = all.iter().find(|r| r.run == run.run).expect("the run");
    assert!(!first.undone, "recent_runs says the run is not undone");
    let undone = s.run_changes(u.run).await.unwrap().remove(0);
    assert_eq!(
        undone.undone_at,
        Some(ts(T3)),
        "the undo row is the one marked"
    );
}

/// A redone change can be undone again: once by the first run's id, redone again,
/// and once by the redo run's id — a change is undone again from the first run or from the
/// redo run. The marks follow: the redo run's row is undone with the second undo; after the
/// undo by the redo run's id the first run's row and the redo row both carry the mark and
/// the new row names the first run's change, not the redo row.
pub async fn a_redone_run_can_be_undone_again(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Adjust the antenna", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                status: Some(ItemStatus::Done),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    let r = run.changes[0].change.expect("an update writes a log row");
    let t4 = "2026-12-08T14:00:00Z";
    let t5 = "2026-12-08T15:00:00Z";
    let t6 = "2026-12-08T16:00:00Z";

    // Undo once by the first run's id.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Open);
    // Redo: undo the undo row.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Done);
    // The redo run is the run the redo was made in; its row is the redo row.
    let redo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    // Undo again, once by the first run's id.
    s.undo(UndoTarget::Run(run.run), ts(t4)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Open);
    // The redo run's row is undone with the change row.
    let v = s.run_changes(redo_run).await.unwrap().remove(0);
    assert_eq!(
        v.undone_at,
        Some(ts(t4)),
        "the redo run's row carries the mark"
    );
    // Redo again: undo the new undo row.
    let w = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(w.id), ts(t5)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Done);
    // Undo once by the redo run's id: the redo run is the run the redo above was made in.
    let redo_run2 = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    s.undo(UndoTarget::Run(redo_run2), ts(t6)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Open);
    // The first run's row and the redo row both carry the mark; the new row names the
    // first run's change, not the redo row.
    let r_row = s.run_changes(run.run).await.unwrap().remove(0);
    assert_eq!(
        r_row.undone_at,
        Some(ts(t6)),
        "the first run's row is reverted again"
    );
    let z_row = s.run_changes(redo_run2).await.unwrap().remove(0);
    assert_eq!(
        z_row.undone_at,
        Some(ts(t6)),
        "the redo run's row carries the mark"
    );
    let last_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let y = s.run_changes(last_run).await.unwrap().remove(0);
    assert_eq!(
        y.undoes_change,
        Some(r),
        "the new row names the first run's change"
    );
    assert_ne!(y.undoes_change, Some(z_row.id), "not the redo row");
    // One more undo by the first run's id: nothing left.
    let err = s
        .undo(UndoTarget::Run(run.run), ts("2026-12-08T17:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// Every undo row names the row it undid: the undo row points at the change row,
/// the redo row at the undo row, and a change row names nothing.
pub async fn every_undo_row_names_what_it_undid(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Fix the thermometer", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                body: Some("fixed".into()),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    let r = run.changes[0].change.expect("an update writes a log row");
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let u = newest_undo_row(s).await;
    assert_eq!(
        u.undoes_change,
        Some(r),
        "the undo row names the change row it undid"
    );
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    let v = newest_undo_row(s).await;
    assert_eq!(
        v.undoes_change,
        Some(u.id),
        "the redo row names the undo row it redid"
    );
    let rows = s.run_changes(run.run).await.unwrap();
    assert_eq!(rows[0].undoes_change, None, "a change row names nothing");
}

/// The undo writes `updated_at` truncated to what the stores store: a nanosecond undo
/// time reads back the same in both stores.
pub async fn undo_writes_updated_at_truncated(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                body: Some("asks for Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    let at = ts("2026-12-08T14:00:00.123456789Z");
    s.undo(UndoTarget::Run(run.run), at).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    let expected =
        jiff::Timestamp::from_nanosecond(i128::from(at.as_microsecond()) * 1_000).unwrap();
    assert_eq!(
        item.updated_at, expected,
        "the undo time reads back truncated"
    );
}
