//! The kind filter and the rows left in effect: a `User` run carrying the same
//! capture is never taken, the blocks a filing undo must not cross, and the page a
//! filing undo retracts with its item.

use super::super::super::{FullStore, T0, T1, T2, T3};
use super::super::one;
use super::{apply_captured, capture, newest_undo_run, update_body, update_title};
use crate::fixtures::{create, ts};
use letopis_core::change::{ChangeOp, ChangeSet, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope, PageSection};

/// The kind filter: a `User` run carrying the same capture (a proposal
/// Accept) is never taken by the filing undo. It blocks the undo when it touched a
/// field the filing or its follow-ups touched — naming that run, nothing written —
/// and stays when it touched a field nothing else did. A filing run of another
/// capture blocks the same way.
pub async fn an_owner_run_with_the_same_capture_blocks_the_filing_undo(s: &impl FullStore) {
    // Case 1: the user's run carries the capture and edits the field the filing
    // touched — the whole undo is refused, naming the user's run.
    let c1 = capture(s, T0).await;
    let o1 = one(s, ItemKind::Note, "Old note", &[]).await;
    let filing1 = apply_captured(
        s,
        RunKind::Filing,
        c1,
        vec![update_body(o1, "from filing")],
        T1,
    )
    .await;
    let owner1 = apply_captured(
        s,
        RunKind::User,
        c1,
        vec![update_body(o1, "owner's own")],
        T2,
    )
    .await;
    let err = s
        .undo(UndoTarget::Filing(filing1.run), ts(T3))
        .await
        .unwrap_err();
    let StoreError::Changed { later, .. } = &err else {
        panic!("the undo is refused: {err:?}");
    };
    assert_eq!(
        later.clone().expect("the block names the run").run,
        owner1.run,
        "the owner's run is named"
    );
    assert_eq!(
        s.item(o1).await.unwrap().unwrap().body,
        "owner's own",
        "nothing of the undo was written"
    );
    assert_eq!(
        s.run_changes(filing1.run).await.unwrap()[0].undone_at,
        None,
        "the filing's row stands"
    );
    assert!(
        s.recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .is_empty(),
        "no undo run was written"
    );
    // Case 2: the user's run edits a field nothing else touched — the undo goes
    // through and the user's edit stays.
    let c2 = capture(s, T0).await;
    let o2 = one(s, ItemKind::Note, "Old note two", &[]).await;
    let filing2 = apply_captured(
        s,
        RunKind::Filing,
        c2,
        vec![update_body(o2, "from filing")],
        T1,
    )
    .await;
    apply_captured(
        s,
        RunKind::User,
        c2,
        vec![update_title(o2, "owner's title")],
        T2,
    )
    .await;
    let undone = s
        .undo(UndoTarget::Filing(filing2.run), ts(T3))
        .await
        .unwrap();
    assert_eq!(undone.len(), 1, "only the filing's row is taken");
    let o2_item = s.item(o2).await.unwrap().unwrap();
    assert_eq!(o2_item.body, "", "the filing's body edit is reverted");
    assert_eq!(o2_item.title, "owner's title", "the owner's edit stays");
    // Case 3: a filing run of another capture edits the field this filing touched —
    // the undo is refused, naming that run.
    let c3 = capture(s, T0).await;
    let other = capture(s, T0).await;
    let o3 = one(s, ItemKind::Note, "Old note three", &[]).await;
    let filing3 = apply_captured(
        s,
        RunKind::Filing,
        c3,
        vec![update_body(o3, "from filing")],
        T1,
    )
    .await;
    let other_run = apply_captured(
        s,
        RunKind::Filing,
        other,
        vec![update_body(o3, "from elsewhere")],
        T2,
    )
    .await;
    let err = s
        .undo(UndoTarget::Filing(filing3.run), ts(T3))
        .await
        .unwrap_err();
    let StoreError::Changed { later, .. } = &err else {
        panic!("the undo is refused: {err:?}");
    };
    assert_eq!(
        later.clone().expect("the block names the run").run,
        other_run.run,
        "the other capture's filing run is named"
    );
    assert_eq!(
        s.item(o3).await.unwrap().unwrap().body,
        "from elsewhere",
        "nothing of the undo was written"
    );
}

/// A filing undo whose item a page block cites retracts the block with it:
/// the retraction row is the undo run's last — the highest `op_index` — checked after
/// a real block shift, a `Check` run of the same capture the undo takes too; undoing the undo run brings the item and the block back.
pub async fn a_filing_undo_retracts_a_pages_block_and_its_undo_brings_it_back(s: &impl FullStore) {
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
    // A me page whose block cites the item.
    let page_set = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::CreatePage {
            question: "What waits on money?".into(),
            scope: PageScope::Me,
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "the dream found a pattern".into(),
        }],
        role: None,
        model: None,
    };
    s.apply(page_set, ts(T2)).await.unwrap();
    let page = s
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("created");
    let fill = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: vec![PageSection {
                name: "Waiting".to_string(),
                blocks: vec![PageBlock::new("rent waits on money", vec![a])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(ts(T2)),
            reason: "the first build".to_string(),
        }],
        role: None,
        model: None,
    };
    s.apply(fill, ts(T2)).await.unwrap();
    // A Check run of the same capture: the filing undo takes it too,
    // so its block shifts the undo run's op_index — the retraction row must still
    // come last, after the highest shifted row.
    apply_captured(
        s,
        RunKind::Check,
        c,
        vec![update_body(a, "rent is due")],
        T2,
    )
    .await;
    // The filing undo: the item dies and the block goes with it — the retraction row
    // is the undo run's last, after the shifted blocks.
    s.undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        page.sections.is_empty(),
        "the block citing the item is gone"
    );
    let undo_run = newest_undo_run(s).await;
    let rows = s.run_changes(undo_run).await.unwrap();
    assert_eq!(
        rows.len(),
        3,
        "the undo reverts the filing and check rows and retracts the block"
    );
    let last = rows.last().expect("the rows");
    assert_eq!(
        last.page,
        Some(page.id),
        "the retraction row is the undo run's last, after the block shift"
    );
    assert!(last.item.is_none(), "the retraction row touches no item");
    // Undoing the undo run: the item comes back and the block with it.
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_ne!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the item is back"
    );
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(page.sections[0].blocks.len(), 1, "the block is restored");
    assert_eq!(page.sections[0].blocks[0].based_on, vec![a]);
}

/// A filing undo takes only the rows still in effect: a row the user
/// already undone is left alone, and undoing the undo run brings back only the rest.
pub async fn a_filing_undo_takes_only_the_rows_still_in_effect(s: &impl FullStore) {
    let c = capture(s, T0).await;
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
    // The user already undid the second row: it stays out.
    let b_row = filing.changes[1].change.expect("the create writes a row");
    s.undo(UndoTarget::Change(b_row), ts(T2)).await.unwrap();
    // The filing undo takes only the first row.
    let undone = s
        .undo(UndoTarget::Filing(filing.run), ts(T3))
        .await
        .unwrap();
    assert_eq!(undone.len(), 1, "only the row still in effect is taken");
    assert_eq!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the taken row is reverted"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the owner's undo stands"
    );
    // Undoing the undo run brings back only the rest.
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_ne!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the taken row is back"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the undone row stays out"
    );
}

/// a `Check` or `Answer` set for a capture whose filing was undone is
/// refused — nothing is written. A capture without filing rows, a filing only partly
/// undone, and a filing undone then redone all still take the set: the guard refuses
/// only when every filing row is undone right now.
pub async fn a_check_set_for_an_undone_filing_is_refused(s: &impl FullStore) {
    let c = capture(s, T0).await;
    let o = one(s, ItemKind::Note, "Old note", &[]).await;
    let filing = apply_captured(
        s,
        RunKind::Filing,
        c,
        vec![update_body(o, "from filing")],
        T1,
    )
    .await;
    // The user undid the filing run (the receipt's button undoes a run).
    s.undo(UndoTarget::Run(filing.run), ts(T2)).await.unwrap();
    // A Check set for the same capture: refused, nothing written.
    let err = s
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: Some(c),
                ops: vec![update_body(o, "check fix")],
                role: None,
                model: None,
            },
            ts(T3),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    // An Answer set for it too.
    let err = s
        .apply(
            ChangeSet {
                run: RunKind::Answer,
                capture: Some(c),
                ops: vec![update_body(o, "price fix")],
                role: None,
                model: None,
            },
            ts(T3),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    // Nothing was written: the item stays as the undo left it, and no run exists.
    assert_eq!(
        s.item(o).await.unwrap().unwrap().body,
        "",
        "the undo stands"
    );
    assert!(
        s.recent_runs(Some(RunKind::Check), 5)
            .await
            .unwrap()
            .is_empty(),
        "the refused Check set wrote no run"
    );
    assert!(
        s.recent_runs(Some(RunKind::Answer), 5)
            .await
            .unwrap()
            .is_empty(),
        "the refused Answer set wrote no run"
    );
    // A capture without filing rows still applies: a User run of its own, then the
    // Check set goes through.
    let c2 = capture(s, T0).await;
    apply_captured(
        s,
        RunKind::User,
        c2,
        vec![update_body(o, "owner's own")],
        T1,
    )
    .await;
    apply_captured(
        s,
        RunKind::Check,
        c2,
        vec![update_body(o, "check on a capture without filing")],
        T3,
    )
    .await;
    assert_eq!(
        s.item(o).await.unwrap().unwrap().body,
        "check on a capture without filing",
        "a capture without filing rows is not refused"
    );
    // One of two filing rows undone: the filing is not fully undone, so the Check set
    // applies. This fails if "all undone" becomes "any undone".
    let cb = capture(s, T0).await;
    let ob1 = one(s, ItemKind::Note, "Note one", &[]).await;
    let ob2 = one(s, ItemKind::Note, "Note two", &[]).await;
    let filing_b = apply_captured(
        s,
        RunKind::Filing,
        cb,
        vec![
            update_body(ob1, "from filing one"),
            update_body(ob2, "from filing two"),
        ],
        T1,
    )
    .await;
    let row1 = filing_b.changes[0].change.expect("the filing writes a row");
    s.undo(UndoTarget::Change(row1), ts(T2)).await.unwrap();
    apply_captured(
        s,
        RunKind::Check,
        cb,
        vec![update_body(ob2, "check fix two")],
        T3,
    )
    .await;
    assert_eq!(
        s.item(ob2).await.unwrap().unwrap().body,
        "check fix two",
        "a partly undone filing still takes the check"
    );
    // All undone and then redone: the redo put the filing back in effect, so the
    // Check set applies.
    let cc = capture(s, T0).await;
    let oc = one(s, ItemKind::Note, "Note c", &[]).await;
    let filing_c = apply_captured(
        s,
        RunKind::Filing,
        cc,
        vec![update_body(oc, "from filing c")],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(filing_c.run), ts(T2)).await.unwrap();
    let undo_run = newest_undo_run(s).await;
    let u = s.run_changes(undo_run).await.unwrap().remove(0).id;
    s.undo(UndoTarget::Change(u), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    apply_captured(
        s,
        RunKind::Check,
        cc,
        vec![update_body(oc, "check fix c")],
        "2026-12-08T15:00:00Z",
    )
    .await;
    assert_eq!(
        s.item(oc).await.unwrap().unwrap().body,
        "check fix c",
        "a redone filing takes the check"
    );
}
