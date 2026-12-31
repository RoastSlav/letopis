//! Contract: the collection levels on the way back: the saved level
/// comes back, a member made sensitive between undo and redo raises the restored
/// collection, and an add redo raises an existing collection as apply does. Registered
/// under the `collections` group (re-exported by [`super`]).
use super::redo::{create_run_at, newest_undo_run};
use super::{
    FullStore, T0, T1, T2, add, apply_ops, collection_id, collection_of, create_with_members,
    seed_items,
};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeRecord, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};

/// A sensitive collection keeps its level on the way back: created at
/// the Normal level with a Normal member, raised by a later sensitive member, the
/// sensitive member taken out again (the level does not go down by itself), undone,
/// redone — every restored member is Normal, so `Sensitive` can come only from the
/// saved level, not the op's.
pub async fn redo_keeps_a_sensitive_collection_sensitive(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump", "Fix the brake"]).await;
    // A sensitive item for the raise.
    let mut draft = ItemDraft::new(ItemKind::Task, "Secret note");
    draft.sensitivity = Sensitivity::Sensitive;
    let secret = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "private".into(),
        }],
        T0,
    )
    .await
    .created(0)
    .expect("created");
    // Run 1: create at the Normal level with a Normal member.
    let (run1, home) = create_run_at(s, "Home lab", &items[..1], T1).await;
    // A later run adds the sensitive member: the collection rises.
    apply_ops(s, RunKind::Tidy, vec![add(home, secret)], T2).await;
    assert_eq!(
        collection_of(s, home).await.sensitivity,
        Sensitivity::Sensitive,
        "raised by the member"
    );
    // The sensitive member is taken out again: the level stays — it does not go
    // down by itself.
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::RemoveFromCollection {
            collection: home,
            item: secret,
            reason: "it does not fit".into(),
        }],
        "2026-12-08T12:30:00Z",
    )
    .await;
    assert_eq!(
        collection_of(s, home).await.sensitivity,
        Sensitivity::Sensitive,
        "the level does not go down by itself"
    );
    // Undo run 1: the collection goes with its memberships.
    s.undo(UndoTarget::Run(run1), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    // Redo the create's undo row: the saved level comes back.
    s.undo(
        UndoTarget::Change(newest_create_undo_row(s).await.id),
        ts("2026-12-08T14:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(
        collection_of(s, home).await.sensitivity,
        Sensitivity::Sensitive,
        "the saved level comes back"
    );
}

/// A member made sensitive between undo and redo raises the restored collection: the redo takes the stricter of the saved level and the member's
/// current one.
pub async fn redo_raises_a_collection_for_a_member_made_sensitive(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump"]).await;
    // Run 1: create at the Normal level with a Normal member.
    let (run1, home) = create_run_at(s, "Home lab", &items[..1], T1).await;
    // Undo: the collection goes.
    s.undo(UndoTarget::Run(run1), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    // The member is made sensitive between undo and redo.
    make_sensitive(s, items[0], T2).await;
    // Redo the create's undo row: the restored collection rises to the member's level.
    s.undo(
        UndoTarget::Change(newest_create_undo_row(s).await.id),
        ts("2026-12-08T13:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(
        collection_of(s, home).await.sensitivity,
        Sensitivity::Sensitive,
        "the member's level raised it"
    );
}

/// An add redo into an existing Normal collection raises it for a sensitive member: the add raises the level as apply does, from the member's current
/// sensitivity.
pub async fn redo_raises_a_collection_for_a_sensitive_add(s: &impl FullStore) {
    let items = seed_items(s, &["Order the pump"]).await;
    create_with_members(s, "Home lab", &[]).await;
    let home = collection_id(s, "Home lab").await;
    // Run: the add of the member at the Normal level.
    let run = apply_ops(s, RunKind::Tidy, vec![add(home, items[0])], T2)
        .await
        .run;
    // Undo: the member is out.
    s.undo(UndoTarget::Run(run), ts("2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    // The member is made sensitive meanwhile.
    make_sensitive(s, items[0], T2).await;
    // Redo the add's undo row: the add raises the collection as apply does.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-08T13:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(
        collection_of(s, home).await.sensitivity,
        Sensitivity::Sensitive,
        "the add raised it"
    );
}

/// The create's undo row of the newest undo run.
async fn newest_create_undo_row(s: &impl FullStore) -> ChangeRecord {
    let undo_run = newest_undo_run(s).await;
    s.run_changes(undo_run)
        .await
        .unwrap()
        .into_iter()
        .find(|row| matches!(row.op, ChangeOp::CreateCollection { .. }))
        .expect("the create's undo row")
}

/// Makes `item` sensitive.
async fn make_sensitive(s: &impl FullStore, item: ItemId, at: &str) {
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: "private".into(),
        }],
        at,
    )
    .await;
}
