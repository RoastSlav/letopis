//! Contract: undoing an undo of collection runs: a created collection comes
//! back as the undo saved it — id, name, `created_at`, sensitivity and the members that
//! still exist — and a create whose id or name is taken since refuses. Registered under
//! the `collections` group (re-exported by [`super`]).

use super::{
    FullStore, T0, T1, T2, add, apply_ops, collection_id, collection_of, create_collection,
    create_with_members, seed_items,
};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, CollectionRef, ItemRef, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::{CollectionId, ItemId, RunId};
use letopis_core::item::Sensitivity;

/// The newest undo run.
pub(super) async fn newest_undo_run(s: &impl FullStore) -> RunId {
    s.recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run
}

/// Create `name` with `items` as members in one run at `at`; returns the run and the
/// collection's id.
pub(super) async fn create_run_at(
    s: &impl FullStore,
    name: &str,
    items: &[ItemId],
    at: &str,
) -> (RunId, CollectionId) {
    let mut ops = vec![create_collection(name)];
    ops.extend(items.iter().map(|item| ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(*item),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    }));
    let run = apply_ops(s, RunKind::Tidy, ops, at).await.run;
    let id = collection_id(s, name).await;
    (run, id)
}

/// Undoing the undo of a collection run restores the collection as the undo saved it: the same id, name, sensitivity and `created_at`, and both members — the one
/// the run added and the one a later run added, read into the before-image before any
/// arm acts. The redo here aims at the create's undo row alone, so the add row's own
/// re-apply (its own test below) stays out of it.
pub async fn redo_of_a_collection_run_restores_it_with_its_members(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    // Run 1: the create with the first member.
    let (run1, home) = create_run_at(s, "Home lab", &items[..1], T1).await;
    let saved = collection_of(s, home).await;
    // A later run adds the second member.
    apply_ops(s, RunKind::Tidy, vec![add(home, items[1])], T2).await;
    // Undo run 1: the collection goes with both memberships.
    s.undo(UndoTarget::Run(run1), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.collections().await.unwrap().is_empty(),
        "the collection is gone"
    );
    // Redo the create's undo row: the collection comes back as the undo saved it.
    let undo_run = newest_undo_run(s).await;
    let u_create = s
        .run_changes(undo_run)
        .await
        .unwrap()
        .into_iter()
        .find(|row| matches!(row.op, ChangeOp::CreateCollection { .. }))
        .expect("the create's undo row");
    s.undo(UndoTarget::Change(u_create.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let restored = collection_of(s, home).await;
    assert_eq!(restored.id, home, "the same id");
    assert_eq!(restored.name, saved.name, "the same name");
    assert_eq!(
        restored.sensitivity, saved.sensitivity,
        "the same sensitivity"
    );
    assert_eq!(restored.created_at, saved.created_at, "the same created_at");
    let mut members = s.collection_items(home).await.unwrap();
    members.sort();
    let mut expected = vec![items[0], items[1]];
    expected.sort();
    assert_eq!(members, expected, "both members are back");
}

/// A create whose name is taken since refuses: the run's add row is re-applied
/// first and the create refuses on the newer collection holding the name — the whole undo
/// is rolled back with it, the add row's membership and the run count untouched.
pub async fn redo_refuses_a_collection_name_taken_since(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump"]).await;
    // An existing collection for the run's first row.
    create_with_members(s, "Kitchen", &[]).await;
    let kitchen = collection_id(s, "Kitchen").await;
    // Run 1: an add to Kitchen, then the create — the create is the second row the
    // redo handles.
    let ops = vec![add(kitchen, items[0]), create_collection("Home lab")];
    let run1 = apply_ops(s, RunKind::Tidy, ops, T1).await.run;
    let old = collection_id(s, "Home lab").await;
    // Undo run 1: the add comes off, the created collection goes.
    s.undo(UndoTarget::Run(run1), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    // The name is taken since: a newer "Home lab".
    create_with_members(s, "Home lab", &[]).await;
    let newer = collection_id(s, "Home lab").await;
    assert_ne!(old, newer);
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo the undo run: the add row is re-applied first, the create row refuses —
    // the whole undo is rolled back with it.
    let err = s
        .undo(
            UndoTarget::Run(newest_undo_run(s).await),
            ts("2026-12-08T13:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    assert!(
        !s.collection_items(kitchen)
            .await
            .unwrap()
            .contains(&items[0]),
        "the add rolled back"
    );
    let listed = s.collections().await.unwrap();
    assert_eq!(listed.len(), 2, "Kitchen and the newer Home lab only");
    assert!(listed.iter().any(|(c, _)| c.id == newer));
    assert!(!listed.iter().any(|(c, _)| c.id == old));
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
    let rows = s.run_changes(run1).await.unwrap();
    assert!(
        rows.iter().all(|row| row.undone_at.is_some()),
        "the rows stay undone"
    );
}

/// Undoing the undo of an add puts the member back in; undoing the redo run
/// takes it out again.
pub async fn redo_of_an_add_puts_the_member_back(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    create_with_members(s, "Home lab", &items[..1]).await;
    let home = collection_id(s, "Home lab").await;
    // Run: the add of the second member.
    let run = apply_ops(s, RunKind::Tidy, vec![add(home, items[1])], T2)
        .await
        .run;
    // Undo: the member is out.
    s.undo(UndoTarget::Run(run), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.collection_items(home).await.unwrap(),
        vec![items[0]],
        "the member is out"
    );
    // Redo the undo run: the member goes back in.
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    let mut members = s.collection_items(home).await.unwrap();
    members.sort();
    let mut expected = vec![items[0], items[1]];
    expected.sort();
    assert_eq!(members, expected, "the member is back");
    // Undo the redo run: the member is out again.
    let redo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(redo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.collection_items(home).await.unwrap(),
        vec![items[0]],
        "the member is out again"
    );
}

/// Undoing the undo of a remove takes the member out again: the undo had put it
/// back, the redo re-applies the remove.
pub async fn redo_of_a_remove_takes_the_member_out_again(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump"]).await;
    create_with_members(s, "Home lab", &items).await;
    let home = collection_id(s, "Home lab").await;
    // Run: the remove of the member.
    let run = apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::RemoveFromCollection {
            collection: home,
            item: items[0],
            reason: "it does not fit".into(),
        }],
        T2,
    )
    .await
    .run;
    // Undo: the member is back in.
    s.undo(UndoTarget::Run(run), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.collection_items(home).await.unwrap(),
        vec![items[0]],
        "the undo put it back"
    );
    // Redo the undo run: the remove is re-applied — the member is out again.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-08T13:00:00Z"),
    )
    .await
    .unwrap();
    assert!(
        s.collection_items(home).await.unwrap().is_empty(),
        "the member is out again"
    );
}

/// An add already there succeeds: another run added the member between the undo
/// and the redo, so the re-apply has nothing to do — not a refusal.
pub async fn redo_of_an_add_already_there_succeeds(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump"]).await;
    create_with_members(s, "Home lab", &[]).await;
    let home = collection_id(s, "Home lab").await;
    // Run: the add of the member.
    let run = apply_ops(s, RunKind::Tidy, vec![add(home, items[0])], T2)
        .await
        .run;
    // Undo: the member is out.
    s.undo(UndoTarget::Run(run), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    // Another run adds it meanwhile.
    apply_ops(s, RunKind::Tidy, vec![add(home, items[0])], T2).await;
    assert_eq!(
        s.collection_items(home).await.unwrap(),
        vec![items[0]],
        "the newer run put it back"
    );
    // Redo the undone add: already a member — nothing to do, no refusal.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-08T13:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(
        s.collection_items(home).await.unwrap(),
        vec![items[0]],
        "the member stays in"
    );
}

/// An add to a collection gone since refuses: the run's create row is re-applied
/// first and the add refuses on the deleted collection — the whole undo is rolled back
/// with it, the create's collection not restored.
pub async fn redo_refuses_an_add_to_a_deleted_collection(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    // Run A: Workshop with the first member.
    let (run_a, workshop) = create_run_at(s, "Workshop", &items[..1], T0).await;
    // Run B: "Home lab" created, the second member added to Workshop — the add is the
    // second row the redo handles.
    let mut ops = vec![create_collection("Home lab")];
    ops.push(ChangeOp::AddToCollection {
        collection: CollectionRef::Existing(workshop),
        item: ItemRef::Existing(items[1]),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    });
    let run_b = apply_ops(s, RunKind::Tidy, ops, T1).await.run;
    let home = collection_id(s, "Home lab").await;
    // Undo run A: Workshop goes, its memberships cascade.
    s.undo(UndoTarget::Run(run_a), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    // Undo run B: "Home lab" goes, its rows undone.
    s.undo(UndoTarget::Run(run_b), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo run B's undo: the create row is re-applied first, the add row refuses —
    // Workshop is gone. The whole undo is rolled back with it.
    let err = s
        .undo(
            UndoTarget::Run(newest_undo_run(s).await),
            ts("2026-12-08T13:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    let listed = s.collections().await.unwrap();
    assert!(
        !listed.iter().any(|(c, _)| c.id == home),
        "the create rolled back"
    );
    assert!(
        s.collections_of(items[1]).await.unwrap().is_empty(),
        "the member is in no collection"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// The whole run of a created collection with members, redone and then undone again: the redo restores the collection with its members, undoing the redo
/// run takes the collection and its memberships out again.
pub async fn redo_of_a_collection_run_undone_again_takes_it_out(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    // Run 1: the create with the first member; a later run adds the second.
    let (run1, home) = create_run_at(s, "Home lab", &items[..1], T1).await;
    apply_ops(s, RunKind::Tidy, vec![add(home, items[1])], T2).await;
    // Undo run 1, redo the whole undo run.
    s.undo(UndoTarget::Run(run1), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let restored = collection_of(s, home).await;
    assert_eq!(restored.id, home, "the same id");
    let mut members = s.collection_items(home).await.unwrap();
    members.sort();
    let mut expected = vec![items[0], items[1]];
    expected.sort();
    assert_eq!(members, expected, "both members are back");
    // Undo the redo run: the collection and its memberships go again.
    let redo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(redo_run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.collections().await.unwrap().is_empty(),
        "the collection is gone again"
    );
    assert!(s.collections_of(items[0]).await.unwrap().is_empty());
    assert!(s.collections_of(items[1]).await.unwrap().is_empty());
}
