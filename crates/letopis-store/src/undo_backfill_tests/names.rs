//! The backfill names the target row of every old undo row: the pairing tests of
//! migration 0038. The helpers live in `super`; the mark tests live in `marks`.

use super::{
    create_item, name_nothing, newest_undo_row_id, newest_undo_rows, row, run_backfill, update_run,
};
use crate::pool::PgStore;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind, UndoTarget};
use letopis_core::ports::{ChangeLogRead, KnowledgeWrite};

/// The backfill names the target row of every old undo row by its place: an undo of a
/// two-op run pairs each undo row with the change row of the same op index, and an undo
/// and redo of an update pairs the undo row with the change row and the redo row with the
/// undo row — the redone change reads as in effect again.
#[tokio::test]
async fn the_backfill_names_what_old_undo_rows_undid() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // An undo of a two-op run.
    let a = create_item(&store, "Fix the welder pump", "2026-12-08T10:00:00Z").await;
    let b = create_item(&store, "Fix the thermometer", "2026-12-08T10:00:00Z").await;
    let run = store
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: None,
                ops: vec![
                    ChangeOp::Update {
                        id: a,
                        patch: ItemPatch {
                            title: Some("Welder pump fixed".into()),
                            ..ItemPatch::default()
                        },
                        reason: "test".into(),
                    },
                    ChangeOp::Update {
                        id: b,
                        patch: ItemPatch {
                            title: Some("Thermometer fixed".into()),
                            ..ItemPatch::default()
                        },
                        reason: "test".into(),
                    },
                ],
                role: None,
                model: None,
            },
            "2026-12-08T11:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let r0 = run.changes[0].change.expect("a row");
    let r1 = run.changes[1].change.expect("a row");
    store
        .undo(
            UndoTarget::Run(run.run),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    name_nothing(&store).await;
    run_backfill(&store).await;
    let undo_rows = newest_undo_rows(&store).await;
    assert_eq!(undo_rows.len(), 2);
    assert_eq!(
        row(&store, undo_rows[0].0).await.0,
        Some(r0.0),
        "op 0 pairs with op 0"
    );
    assert_eq!(
        row(&store, undo_rows[1].0).await.0,
        Some(r1.0),
        "op 1 pairs with op 1"
    );
    assert!(
        row(&store, r0.0).await.1,
        "no redo row: the change stays reverted"
    );
    assert!(row(&store, r1.0).await.1);

    // An undo and a redo of an update: the earlier build left the first row marked, so the
    // backfill clears it — the redo is in effect again.
    let item = create_item(&store, "Adjust the antenna", "2026-12-08T10:00:00Z").await;
    let run = store
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: ItemPatch {
                        title: Some("Antenna adjusted".into()),
                        ..ItemPatch::default()
                    },
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            "2026-12-08T11:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let r = run.changes[0].change.expect("a row");
    store
        .undo(
            UndoTarget::Run(run.run),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let undo_run = store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let u = store.run_changes(undo_run).await.unwrap().remove(0).id;
    store
        .undo(
            UndoTarget::Change(u),
            "2026-12-08T13:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let redo_run = store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let v = store.run_changes(redo_run).await.unwrap().remove(0).id;
    // What the earlier build left: the first row marked undone, no row named.
    sqlx::query("UPDATE change_log SET undone_at = $1 WHERE id = $2")
        .bind(crate::time::to_db("2026-12-08T12:00:00Z".parse().unwrap()))
        .bind(r.0)
        .execute(&store.pool)
        .await
        .unwrap();
    name_nothing(&store).await;
    run_backfill(&store).await;
    assert_eq!(
        row(&store, u.0).await.0,
        Some(r.0),
        "the undo row names the change row"
    );
    assert_eq!(
        row(&store, v.0).await.0,
        Some(u.0),
        "the redo row names the undo row"
    );
    assert!(
        !row(&store, r.0).await.1,
        "the redone change reads as in effect again"
    );
    assert!(row(&store, u.0).await.1, "the undo row stays undone");
    assert!(!row(&store, v.0).await.1, "the redo row is in effect");
}

/// A run with two ops of which one was undone singly before the run was undone: each undo
/// row names its own change — the change id and the op index pair them.
#[tokio::test]
async fn the_backfill_pairs_each_undo_row_with_its_own_change() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let a = create_item(&store, "Fix the welder pump", "2026-12-08T10:00:00Z").await;
    let b = create_item(&store, "Fix the thermometer", "2026-12-08T10:00:00Z").await;
    let run = store
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: None,
                ops: vec![
                    ChangeOp::Update {
                        id: a,
                        patch: ItemPatch {
                            title: Some("Welder pump fixed".into()),
                            ..ItemPatch::default()
                        },
                        reason: "test".into(),
                    },
                    ChangeOp::Update {
                        id: b,
                        patch: ItemPatch {
                            title: Some("Thermometer fixed".into()),
                            ..ItemPatch::default()
                        },
                        reason: "test".into(),
                    },
                ],
                role: None,
                model: None,
            },
            "2026-12-08T11:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let r0 = run.changes[0].change.expect("a row");
    let r1 = run.changes[1].change.expect("a row");
    // The second op undone singly, then the run.
    store
        .undo(
            UndoTarget::Change(r1),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let w1 = newest_undo_row_id(&store).await;
    store
        .undo(
            UndoTarget::Run(run.run),
            "2026-12-08T13:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let w0 = newest_undo_row_id(&store).await;
    name_nothing(&store).await;
    run_backfill(&store).await;
    assert_eq!(
        row(&store, w1.0).await.0,
        Some(r1.0),
        "the single undo names its own change"
    );
    assert_eq!(
        row(&store, w0.0).await.0,
        Some(r0.0),
        "the run undo names the change left in it"
    );
    assert!(
        row(&store, r0.0).await.1,
        "no redo rows: both changes stay reverted"
    );
    assert!(row(&store, r1.0).await.1);
}

/// A redone change and a reverted change side by side: the backfill clears only the redone
/// one. An undone undo row names the row it undid, never a change it did not undo — the
/// pairing is on the row ids.
#[tokio::test]
async fn the_backfill_does_not_clear_an_unrelated_change() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let a = create_item(&store, "Fix the welder pump", "2026-12-08T10:00:00Z").await;
    let b = create_item(&store, "Fix the thermometer", "2026-12-08T10:00:00Z").await;
    let (a_run, ra) = update_run(&store, a, "2026-12-08T11:00:00Z").await;
    let (b_run, rb) = update_run(&store, b, "2026-12-08T11:30:00Z").await;
    // Undo a's run and redo it: a's change reads as in effect again.
    store
        .undo(
            UndoTarget::Run(a_run),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let ua = newest_undo_row_id(&store).await;
    store
        .undo(
            UndoTarget::Change(ua),
            "2026-12-08T13:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let va = newest_undo_row_id(&store).await;
    // Undo b's run: b's change stays reverted, its undo row live.
    store
        .undo(
            UndoTarget::Run(b_run),
            "2026-12-08T14:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let ub = newest_undo_row_id(&store).await;
    name_nothing(&store).await;
    run_backfill(&store).await;
    assert_eq!(
        row(&store, ua.0).await.0,
        Some(ra.0),
        "the undo row names its change"
    );
    assert_eq!(
        row(&store, va.0).await.0,
        Some(ua.0),
        "the redo row names its undo row"
    );
    assert_eq!(
        row(&store, ub.0).await.0,
        Some(rb.0),
        "the other undo row names its own"
    );
    assert!(
        !row(&store, ra.0).await.1,
        "the redone change reads as in effect again"
    );
    assert!(
        row(&store, rb.0).await.1,
        "the other change stays reverted: its undo row is not undone"
    );
}
