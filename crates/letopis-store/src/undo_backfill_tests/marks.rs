//! The backfill leaves marks alone where an earlier build's redo must not read as in
//! effect: the mark tests of migration 0038. The helpers live in `super`; the pairing
//! tests live in `names`.

use super::{
    create_item, create_run, mark, name_nothing, newest_undo_row_id, row, run_backfill, update_run,
};
use crate::pool::PgStore;
use letopis_core::change::UndoTarget;
use letopis_core::ports::KnowledgeWrite;

/// A redone CREATE stays marked: an earlier build did not re-apply a create, so the
/// second UPDATE's op list must leave the row as it is.
#[tokio::test]
async fn the_backfill_leaves_a_redone_create_marked() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let (r_run, r, _item) = create_run(&store, "Fix the welder pump", "2026-12-08T10:00:00Z").await;
    store
        .undo(
            UndoTarget::Run(r_run),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let u = newest_undo_row_id(&store).await;
    store
        .undo(
            UndoTarget::Change(u),
            "2026-12-08T13:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let v = newest_undo_row_id(&store).await;
    // What an older build left: the create row still marked.
    mark(&store, r, "2026-12-08T12:00:00Z").await;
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
        row(&store, r.0).await.1,
        "a redone create stays marked: its op is not one an earlier build re-applied"
    );
}

/// A redo that was itself undone (its row marked) leaves the change row marked — the second
/// UPDATE clears only when the redo row is in effect. The undo row the redo row names is no
/// change row and keeps its mark too.
#[tokio::test]
async fn the_backfill_leaves_a_redone_that_was_undone_again_marked() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let item = create_item(&store, "Adjust the antenna", "2026-12-08T10:00:00Z").await;
    let (r_run, r) = update_run(&store, item, "2026-12-08T11:00:00Z").await;
    store
        .undo(
            UndoTarget::Run(r_run),
            "2026-12-08T12:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let u = newest_undo_row_id(&store).await;
    store
        .undo(
            UndoTarget::Change(u),
            "2026-12-08T13:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let v = newest_undo_row_id(&store).await;
    // Undo the redo row: the change is reverted again and the redo row marked.
    store
        .undo(
            UndoTarget::Change(v),
            "2026-12-08T14:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let w = newest_undo_row_id(&store).await;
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
    assert_eq!(
        row(&store, w.0).await.0,
        Some(v.0),
        "the third row names the redo row"
    );
    assert!(
        row(&store, r.0).await.1,
        "the redo row is itself undone: the change stays reverted"
    );
    assert!(
        row(&store, u.0).await.1,
        "the undo row is no change row: it keeps its mark"
    );
}
