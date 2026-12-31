//! The store contract against the in-memory store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the crate-level allow in `src/lib.rs`)"
)]

use letopis_core::change::{ChangeOp, ChangeSet, RunKind, UndoTarget};
use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
use letopis_testkit::MemoryStore;
use letopis_testkit::fixtures::ts;

letopis_testkit::store_contract_tests!(async { Some(MemoryStore::new()) });

/// A leftover is dropped and the undo brings it back, memory side: the caller
/// plants the leftover with `attach_unlogged` — an undo before left it attached
/// with no row.
#[tokio::test]
async fn a_leftover_is_dropped_and_undo_brings_it_back() {
    let store = MemoryStore::new();
    let (item, capture, _) =
        letopis_testkit::contract::knowledge::seed_undone_update(&store, "Call the dentist").await;
    store.attach_unlogged(item, capture);
    let before_item = store.item(item).await.unwrap().unwrap();
    assert!(
        store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the planted leftover is attached"
    );
    let drop = ChangeOp::DropEvidence {
        item,
        capture,
        reason: "leftover of an undone run".into(),
    };
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![drop.clone()],
                role: None,
                model: None,
            },
            ts("2026-12-08T13:00:00Z"),
        )
        .await
        .unwrap();
    assert!(
        applied.changes.iter().all(|change| change.change.is_some()),
        "the drop writes its row"
    );
    assert!(
        !store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the leftover comes off"
    );
    // Nothing else about the item changes: `updated_at` and the
    // sensitivity stay through the drop, its undo and its redo.
    let now = store.item(item).await.unwrap().unwrap();
    assert_eq!(
        now.updated_at, before_item.updated_at,
        "the drop leaves updated_at"
    );
    assert_eq!(
        now.sensitivity, before_item.sensitivity,
        "the drop leaves sensitivity"
    );
    store
        .undo(UndoTarget::Run(applied.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert!(
        store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "the undo brings it back"
    );
    let now = store.item(item).await.unwrap().unwrap();
    assert_eq!(
        now.updated_at, before_item.updated_at,
        "the undo leaves updated_at"
    );
    assert_eq!(
        now.sensitivity, before_item.sensitivity,
        "the undo leaves sensitivity"
    );
    let undo_run = store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let undo_row = store.run_changes(undo_run).await.unwrap().remove(0).id;
    store
        .undo(UndoTarget::Change(undo_row), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    assert!(
        !store
            .item(item)
            .await
            .unwrap()
            .unwrap()
            .captures
            .contains(&capture),
        "undoing the undo detaches it again"
    );
    let now = store.item(item).await.unwrap().unwrap();
    assert_eq!(
        now.updated_at, before_item.updated_at,
        "the redo leaves updated_at"
    );
    assert_eq!(
        now.sensitivity, before_item.sensitivity,
        "the redo leaves sensitivity"
    );
    let again = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![drop],
                role: None,
                model: None,
            },
            ts("2026-12-08T16:00:00Z"),
        )
        .await
        .unwrap();
    assert!(
        again.changes.iter().all(|change| change.change.is_none()),
        "nothing left to drop"
    );
}

/// The leftover listing, memory side: one planted leftover lists, and a pair
/// two runs added with only one of them undone does not — the standing run keeps it.
#[tokio::test]
async fn leftover_evidence_lists_only_what_no_standing_run_added() {
    let store = MemoryStore::new();
    let (item, capture, run) =
        letopis_testkit::contract::knowledge::seed_undone_update(&store, "Call the dentist").await;
    store.attach_unlogged(item, capture);
    letopis_testkit::contract::knowledge::seed_half_undone_pair(&store, "Adjust the antenna").await;
    let found = store.leftover_evidence().await.unwrap();
    assert_eq!(
        found.len(),
        1,
        "only the planted leftover lists, the standing pair does not: {found:?}"
    );
    assert_eq!(found[0].item, item);
    assert_eq!(found[0].capture, capture);
    assert_eq!(found[0].run, run, "the latest adding run");
}

/// The redo of the repair, memory side: the original run is redone,
/// the evidence stands again, and undoing the repair's undo keeps it attached.
#[tokio::test]
async fn undo_of_the_repair_keeps_a_redone_source() {
    let store = MemoryStore::new();
    let (item, capture, _) =
        letopis_testkit::contract::knowledge::seed_undone_update(&store, "Call the dentist").await;
    store.attach_unlogged(item, capture);
    letopis_testkit::contract::knowledge::undo_of_the_repair_keeps_a_standing_source(
        &store, item, capture, true,
    )
    .await;
}

/// … the other way: a new run updates the item from the same capture, the evidence
/// stands again, and undoing the repair's undo keeps it attached.
#[tokio::test]
async fn undo_of_the_repair_keeps_a_new_run_source() {
    let store = MemoryStore::new();
    let (item, capture, _) =
        letopis_testkit::contract::knowledge::seed_undone_update(&store, "Call the dentist").await;
    store.attach_unlogged(item, capture);
    letopis_testkit::contract::knowledge::undo_of_the_repair_keeps_a_standing_source(
        &store, item, capture, false,
    )
    .await;
}
