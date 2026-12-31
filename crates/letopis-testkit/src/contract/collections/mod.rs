//! Contract: collections: create, membership, reading back, and undo.
//!
//! A collection is not an item: it gets its own table, and every membership change travels
//! through the change log, so undo works the same way as for items. The redo tests live
//! in [`redo`], re-exported here.

mod redo;
pub use redo::*;
mod redo_level;
pub use redo_level::*;

use super::{FullStore, T0, T1, T2, apply_ops};
use crate::fixtures::{create, ts};
use letopis_core::change::{
    ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemRef, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::{ItemKind, Sensitivity};

/// Seeds one task per title in a single run and returns their ids in order.
async fn seed_items(s: &impl FullStore, titles: &[&str]) -> Vec<ItemId> {
    let ops: Vec<ChangeOp> = titles
        .iter()
        .map(|title| create(ItemKind::Task, title, &[]))
        .collect();
    let run = apply_ops(s, RunKind::Filing, ops, T0).await;
    titles
        .iter()
        .enumerate()
        .map(|(at, _)| run.created(at).expect("created"))
        .collect()
}

/// One `CreateCollection` (at the Normal request level; the contract runs are not
/// sensitivity-pinned).
fn create_collection(name: &str) -> ChangeOp {
    ChangeOp::CreateCollection {
        name: name.to_string(),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    }
}

/// One `AddToCollection` at an existing collection and item.
fn add(collection: CollectionId, item: ItemId) -> ChangeOp {
    ChangeOp::AddToCollection {
        collection: CollectionRef::Existing(collection),
        item: ItemRef::Existing(item),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    }
}

/// The id of the one collection named `name` (case-insensitively, Unicode-folded).
async fn collection_id(s: &impl FullStore, name: &str) -> CollectionId {
    let folded = name.to_lowercase();
    s.collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.name.to_lowercase() == folded)
        .map(|(collection, _)| collection.id)
        .unwrap_or_else(|| panic!("no collection named {name:?}"))
}

/// Create and add in one set: the adds refer to the create with `CollectionRef::New(0)`.
async fn create_with_members(s: &impl FullStore, name: &str, items: &[ItemId]) -> CollectionId {
    let mut ops = vec![create_collection(name)];
    ops.extend(items.iter().map(|item| ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(*item),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    }));
    apply_ops(s, RunKind::Tidy, ops, T1).await;
    collection_id(s, name).await
}

/// Collections come back with their member counts, most members first.
pub async fn create_and_list_with_counts(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake", "Call the plumber"]).await;
    let home = create_with_members(s, "Home lab", &items[..2]).await;
    let trip = create_with_members(s, "Trip to Japan", &items[2..]).await;

    let listed = s.collections().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0], (collection_of(s, home).await, 2));
    assert_eq!(listed[1], (collection_of(s, trip).await, 1));
    assert_ne!(home, trip);

    // Adding one more member raises the count on the next list.
    apply_ops(s, RunKind::Tidy, vec![add(home, items[2])], T2).await;
    let listed = s.collections().await.unwrap();
    assert_eq!(listed[0].1, 3, "the count follows the membership");
}

/// A collection reads back its members; an item reads back its collections.
pub async fn collection_items_and_collections_of(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake", "Call the plumber"]).await;
    let home = create_with_members(s, "Home lab", &items[..2]).await;
    apply_ops(s, RunKind::Tidy, vec![add(home, items[1])], T2).await;

    let mut members = s.collection_items(home).await.unwrap();
    members.sort();
    let mut expected = vec![items[0], items[1]];
    expected.sort();
    assert_eq!(
        members, expected,
        "the membership is exactly the added items"
    );

    let mut of = s.collections_of(items[0]).await.unwrap();
    of.retain(|collection| collection.id == home);
    assert_eq!(of.len(), 1);
    assert!(
        s.collections_of(items[2]).await.unwrap().is_empty(),
        "an item in no collection comes back empty"
    );
}

/// Undoing a run that created a collection removes the collection and its memberships; the
/// items themselves stay.
pub async fn undo_of_create_removes_the_collection_and_members(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    let run = create_run(s, "Home lab", &items).await;
    assert_eq!(s.collections().await.unwrap().len(), 1);

    s.undo(UndoTarget::Run(run), ts(T2)).await.unwrap();

    assert!(
        s.collections().await.unwrap().is_empty(),
        "the collection is gone"
    );
    for item in &items {
        assert!(
            s.item(*item).await.unwrap().is_some(),
            "the items themselves are untouched"
        );
        assert!(s.collections_of(*item).await.unwrap().is_empty());
    }
}

/// Undoing an add removes just that one membership; the collection and its other members
/// stay.
pub async fn undo_of_add_removes_just_that_one(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake", "Call the plumber"]).await;
    create_with_members(s, "Home lab", &items[..2]).await;
    let home = collection_id(s, "Home lab").await;

    let run = apply_ops(s, RunKind::Tidy, vec![add(home, items[2])], T2)
        .await
        .run;
    assert_eq!(s.collections().await.unwrap()[0].1, 3);

    s.undo(UndoTarget::Run(run), ts(T2)).await.unwrap();

    let listed = s.collections().await.unwrap();
    assert_eq!(listed.len(), 1, "the collection stays");
    assert_eq!(listed[0].1, 2, "only the added membership is gone");
    let mut members = s.collection_items(home).await.unwrap();
    members.sort();
    let mut expected = vec![items[0], items[1]];
    expected.sort();
    assert_eq!(members, expected);
}

/// A name is unique case-insensitively: a second collection with the same name is refused,
/// and the refused set writes nothing.
pub async fn a_duplicate_name_is_refused(s: &impl FullStore) {
    seed_items(s, &["Order the pump"]).await;
    create_with_members(s, "Home lab", &[]).await;

    let err = s
        .apply(
            ChangeSet {
                run: RunKind::Tidy,
                capture: None,
                ops: vec![create_collection("home LAB")],
                role: None,
                model: None,
            },
            ts(T2),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a duplicate name is a conflict: {err:?}"
    );
    assert_eq!(s.collections().await.unwrap().len(), 1);
}

/// Names are unique under Unicode case folding too: "Поездка" and
/// "поездка" are one collection in both stores.
pub async fn non_ascii_duplicate_names_conflict(s: &impl FullStore) {
    seed_items(s, &["Order the pump"]).await;
    create_with_members(s, "Поездка", &[]).await;

    let err = s
        .apply(
            ChangeSet {
                run: RunKind::Tidy,
                capture: None,
                ops: vec![create_collection("поездка")],
                role: None,
                model: None,
            },
            ts(T2),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a non-ASCII duplicate name is a conflict: {err:?}"
    );
    assert_eq!(s.collections().await.unwrap().len(), 1);
}

/// Counts follow live members only: a removed item is no longer "in" the collection,
/// while the membership row itself stays.
pub async fn removed_members_do_not_count(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    let home = create_with_members(s, "Home lab", &items).await;
    assert_eq!(s.collections().await.unwrap()[0].1, 2);

    apply_ops(
        s,
        RunKind::Check,
        vec![ChangeOp::Remove {
            id: items[0],
            reason: "duplicate".into(),
        }],
        T2,
    )
    .await;

    let listed = s.collections().await.unwrap();
    assert_eq!(listed[0].1, 1, "the removed member does not count");
    assert_eq!(
        s.collection_items(home).await.unwrap().len(),
        2,
        "the membership row stays"
    );
}

/// Undoing a create after a later run touched the collection: the collection and its
/// memberships go, and undoing the later run's remove still succeeds — the collection is
/// gone, so the membership is not re-added, and the store skips it instead of failing on
/// the foreign key (matching the memory store).
pub async fn undo_after_a_later_run_touched_the_collection(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    let created = create_run(s, "Home lab", &items[..1]).await;
    let home = collection_id(s, "Home lab").await;
    let remove_run = apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::RemoveFromCollection {
            collection: home,
            item: items[0],
            reason: "it does not fit".into(),
        }],
        T2,
    )
    .await;

    s.undo(UndoTarget::Run(created), ts(T2)).await.unwrap();
    assert!(
        s.collections().await.unwrap().is_empty(),
        "the collection and its memberships are gone"
    );

    let row = remove_run.changes[0]
        .change
        .expect("a remove writes a log row");
    s.undo(UndoTarget::Change(row), ts(T2)).await.unwrap();
    assert!(s.collections().await.unwrap().is_empty());
}

/// Create (run 1) plus a later add (run 2): undoing run 1 removes the collection and its
/// memberships; undoing run 2's add afterwards is a no-op, not an error.
pub async fn undo_of_a_create_after_a_later_add_is_no_error(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    let created = create_run(s, "Home lab", &items[..1]).await;
    let home = collection_id(s, "Home lab").await;
    let add_run = apply_ops(s, RunKind::Tidy, vec![add(home, items[1])], T2).await;

    s.undo(UndoTarget::Run(created), ts(T2)).await.unwrap();
    assert!(
        s.collections().await.unwrap().is_empty(),
        "the collection and its memberships are gone"
    );

    let row = add_run.changes[0].change.expect("an add writes a log row");
    s.undo(UndoTarget::Change(row), ts(T2)).await.unwrap();
    assert!(s.collections().await.unwrap().is_empty());
}

/// A re-add of a member that is already in the collection writes no log row, so undoing
/// that run can never remove the older membership.
pub async fn re_add_of_an_existing_member_writes_no_row(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    create_with_members(s, "Home lab", &items[..1]).await;
    let home = collection_id(s, "Home lab").await;

    let run = apply_ops(s, RunKind::Tidy, vec![add(home, items[0])], T2).await;
    assert!(
        run.changes.iter().all(|c| c.change.is_none()),
        "the re-add wrote no log row"
    );

    // Nothing left in that run to undo — and the older membership is still there.
    let err = s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "nothing to undo: {err:?}"
    );
    assert_eq!(s.collection_items(home).await.unwrap(), vec![items[0]]);
    assert_eq!(s.collections().await.unwrap()[0].1, 1);
}

/// The sticky sensitivity: a create starts the collection at the op's
/// level; adds raise it to the stricter of the two and never lower it.
pub async fn sticky_sensitivity_follows_the_ops(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake", "Call the plumber"]).await;
    let mut ops = vec![ChangeOp::CreateCollection {
        name: "Secret lab".into(),
        sensitivity: Sensitivity::Sensitive,
        reason: "the tidy grouped them".into(),
    }];
    ops.push(ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(items[0]),
        sensitivity: Sensitivity::Sensitive,
        reason: "the tidy grouped them".into(),
    });
    apply_ops(s, RunKind::Tidy, ops, T1).await;
    let secret = collection_id(s, "Secret lab").await;
    assert_eq!(
        s.collections().await.unwrap()[0].0.sensitivity,
        Sensitivity::Sensitive,
        "the create starts at the op's level"
    );

    // A Normal add never lowers it.
    apply_ops(s, RunKind::Tidy, vec![add(secret, items[1])], T2).await;
    let row = s
        .collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.id == secret)
        .expect("listed");
    assert_eq!(row.0.sensitivity, Sensitivity::Sensitive, "never lowered");

    // A Sensitive add raises a Normal collection.
    let home = create_with_members(s, "Home lab", &items[..1]).await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::AddToCollection {
            collection: CollectionRef::Existing(home),
            item: ItemRef::Existing(items[2]),
            sensitivity: Sensitivity::Sensitive,
            reason: "private".into(),
        }],
        T2,
    )
    .await;
    let row = s
        .collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.id == home)
        .expect("listed");
    assert_eq!(
        row.0.sensitivity,
        Sensitivity::Sensitive,
        "a stricter add raised it"
    );
}

/// The member's own sensitivity raises the collection too: adding a
/// Sensitive item to a Normal collection raises it, even when the add runs at the Normal
/// level — the item's own level travels with it.
pub async fn a_sensitive_member_raises_a_normal_collection(s: &impl FullStore) {
    // A Sensitive item, created directly (the seed helper makes Normal items).
    let mut draft = ItemDraft::new(ItemKind::Task, "Secret note");
    draft.sensitivity = Sensitivity::Sensitive;
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "private".into(),
        }],
        T0,
    )
    .await;
    let secret = run.created(0).expect("created");

    // A Normal collection, and a Normal-level add of that Sensitive item.
    let home = create_with_members(s, "Home lab", &[]).await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::AddToCollection {
            collection: CollectionRef::Existing(home),
            item: ItemRef::Existing(secret),
            sensitivity: Sensitivity::Normal,
            reason: "grouping".into(),
        }],
        T1,
    )
    .await;

    let row = s
        .collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.id == home)
        .expect("listed");
    assert_eq!(
        row.0.sensitivity,
        Sensitivity::Sensitive,
        "the member's own level raised the collection"
    );
}

/// The run that creates `name` with `items` as members, for tests that undo it.
async fn create_run(s: &impl FullStore, name: &str, items: &[ItemId]) -> letopis_core::ids::RunId {
    let mut ops = vec![create_collection(name)];
    ops.extend(items.iter().map(|item| ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(*item),
        sensitivity: Sensitivity::Normal,
        reason: "the tidy grouped them".into(),
    }));
    apply_ops(s, RunKind::Tidy, ops, T1).await.run
}

/// One collection by id, for comparing against the listed rows.
async fn collection_of(
    s: &impl FullStore,
    id: CollectionId,
) -> letopis_core::collection::Collection {
    s.collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.id == id)
        .map(|(collection, _)| collection)
        .expect("the collection is listed")
}
