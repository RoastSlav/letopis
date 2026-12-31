//! The plain filing-undo tests: the check's fixes go with the filing, the undo of the
//! undo brings them back, an owner edit blocks, undone-redone-undone and the capture
//! the target needs.

use super::super::super::{FullStore, T0, T1, T2, T3, apply_ops};
use super::super::one;
use super::{apply_captured, capture, newest_undo_run, remove, update_body, update_title};
use crate::fixtures::{create, ts};
use letopis_core::change::{ChangeOp, ItemDraft, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::RunId;
use letopis_core::item::{ItemKind, ItemStatus};

/// The filing undo takes the check's fixes with the filing: the check retitles
/// one created item, removes another as a duplicate and updates an older item; the undo
/// reverts all of it — the created items are removed again, the older item's body comes
/// back — in one undo run.
pub async fn undoing_a_filing_takes_the_checks_fixes_with_it(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let old = one(s, ItemKind::Note, "Old note", &[]).await;
    let before = s.item(old).await.unwrap().unwrap();
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![
            create(ItemKind::Task, "Pay rent", &[]),
            create(ItemKind::Note, "Pay rent again", &[]),
        ],
        T1,
    )
    .await;
    let a = filing.created(0).unwrap();
    let b = filing.created(1).unwrap();
    apply_captured(
        s,
        RunKind::Check,
        c,
        vec![
            update_title(a, "Pay rent now"),
            remove(b),
            update_body(old, "fixed"),
        ],
        T2,
    )
    .await;
    let undone = s
        .undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap();
    assert_eq!(
        undone.len(),
        5,
        "the filing's two creates and the check's three ops"
    );
    assert_eq!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the filing's item is taken back"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the duplicate comes back with the undo and goes with the filing's create"
    );
    assert_eq!(
        s.item(a).await.unwrap().unwrap().title,
        "Pay rent",
        "the check's retitle is reverted too"
    );
    let restored = s.item(old).await.unwrap().unwrap();
    assert_eq!(
        restored.body, before.body,
        "the older item's body comes back"
    );
    // One undo run, one row per reverted row.
    let undo_run = newest_undo_run(s).await;
    let rows = s.run_changes(undo_run).await.unwrap();
    assert_eq!(rows.len(), 5, "one row per reverted row");
    // A second press finds nothing left.
    let err = s
        .undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// Undoing the filing undo brings it all back: the created items return and
/// the check's fixes stand again — the state the undo took away, in the order that
/// built it.
pub async fn redoing_that_undo_brings_all_of_it_back(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let old = one(s, ItemKind::Note, "Old note", &[]).await;
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![
            create(ItemKind::Task, "Pay rent", &[]),
            create(ItemKind::Note, "Pay rent again", &[]),
        ],
        T1,
    )
    .await;
    let a = filing.created(0).unwrap();
    let b = filing.created(1).unwrap();
    apply_captured(
        s,
        RunKind::Check,
        c,
        vec![
            update_title(a, "Pay rent now"),
            remove(b),
            update_body(old, "fixed"),
        ],
        T2,
    )
    .await;
    s.undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap();
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let a_item = s.item(a).await.unwrap().unwrap();
    assert_eq!(a_item.status, ItemStatus::Open, "the created item is back");
    assert_eq!(
        a_item.title, "Pay rent now",
        "the check's retitle stands again"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the check's removal stands again"
    );
    assert_eq!(
        s.item(old).await.unwrap().unwrap().body,
        "fixed",
        "the check's older-item fix stands again"
    );
}

/// An edit by the user to a field the filing or its follow-ups touched blocks the
/// whole filing undo (A1e's rule): the answer names the user's run and
/// nothing of the undo is written.
pub async fn an_owner_edit_blocks_the_whole_filing_undo(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![create(ItemKind::Task, "Pay rent", &[])],
        T1,
    )
    .await;
    let a = filing.created(0).unwrap();
    apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(a, "said at the desk")],
        T2,
    )
    .await;
    let owner = apply_ops(
        s,
        RunKind::User,
        vec![update_body(a, "the owner's own note")],
        "2026-12-08T14:00:00Z",
    )
    .await;
    let err = s
        .undo(UndoTarget::Filing(filing.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap_err();
    let StoreError::Changed { later, .. } = &err else {
        panic!("the undo is refused: {err:?}");
    };
    let later = later.clone().expect("the block names the run");
    assert_eq!(later.run, owner.run, "the owner's run is named");
    assert_eq!(
        s.item(a).await.unwrap().unwrap().body,
        "the owner's own note",
        "nothing of the undo was written"
    );
    let rows = s.run_changes(filing.run).await.unwrap();
    assert_eq!(rows[0].undone_at, None, "the filing's row stands");
}

/// A filing undone, redone and undone again: the third step is the same
/// `Filing` target — the redo left the source rows in effect, so they are taken again.
pub async fn a_filing_undone_redone_and_undone_again(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![create(ItemKind::Task, "Pay rent", &[])],
        T1,
    )
    .await;
    let a = filing.created(0).unwrap();
    apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(a, "said at the desk")],
        T2,
    )
    .await;
    // Undo by the filing target: the item is taken back, the check's body restored.
    s.undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap();
    let taken = s.item(a).await.unwrap().unwrap();
    assert_eq!(taken.status, ItemStatus::Removed);
    assert_eq!(taken.body, "", "the check's body is restored");
    // Redo: undo the undo run.
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let redone = s.item(a).await.unwrap().unwrap();
    assert_eq!(redone.status, ItemStatus::Open, "the item is back");
    assert_eq!(
        redone.body, "said at the desk",
        "the check's fix stands again"
    );
    // Undo again by the same filing target: taken back once more.
    s.undo(UndoTarget::Filing(filing.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    let again = s.item(a).await.unwrap().unwrap();
    assert_eq!(again.status, ItemStatus::Removed);
    assert_eq!(again.body, "", "the check's body is restored again");
}

/// The filing target needs the run's capture: a run without one and an
/// unknown run are both a Conflict — there is nothing their follow-ups can name.
pub async fn a_filing_target_needs_the_runs_capture(s: &impl FullStore) {
    let plain = apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Task, "Pay rent", &[])],
        T1,
    )
    .await;
    let err = s
        .undo(UndoTarget::Filing(plain.run), ts(T2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    let err = s
        .undo(UndoTarget::Filing(RunId::new()), ts(T2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// A check the user already undid is left alone; one they redid is taken:
/// the rows the filing undo takes are exactly the ones in effect.
pub async fn a_check_already_undone_is_left_alone_and_a_redone_one_is_taken(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.body = "from filing".into();
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        T1,
    )
    .await;
    let a = filing.created(0).unwrap();
    // The first check, undone by the user: its row stays marked.
    let check1 = apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(a, "from check1")],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(check1.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    // The second check, undone and redone: its row is in effect again.
    let check2 = apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(a, "from check2")],
        "2026-12-08T14:30:00Z",
    )
    .await;
    s.undo(UndoTarget::Run(check2.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    let undo_run = newest_undo_run(s).await;
    let u2 = s.run_changes(undo_run).await.unwrap().remove(0).id;
    s.undo(UndoTarget::Change(u2), ts("2026-12-08T15:30:00Z"))
        .await
        .unwrap();
    // The filing undo: the redone check's row is taken, the undone one is left.
    s.undo(UndoTarget::Filing(filing.run), ts("2026-12-08T16:00:00Z"))
        .await
        .unwrap();
    let a_item = s.item(a).await.unwrap().unwrap();
    assert_eq!(
        a_item.status,
        ItemStatus::Removed,
        "the filing's item is taken back"
    );
    assert_eq!(
        a_item.body, "from filing",
        "the redone check's fix is reverted; the undone one stays undone"
    );
    let check1_rows = s.run_changes(check1.run).await.unwrap();
    assert_eq!(
        check1_rows[0].undone_at,
        Some(ts("2026-12-08T14:00:00Z")),
        "the undone check is left alone"
    );
    let check2_rows = s.run_changes(check2.run).await.unwrap();
    assert_eq!(
        check2_rows[0].undone_at,
        Some(ts("2026-12-08T16:00:00Z")),
        "the redone check is taken"
    );
}
