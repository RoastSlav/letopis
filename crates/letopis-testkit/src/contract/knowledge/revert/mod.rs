//! Contract: undo keeps later edits: only the keys the change touched come
//! back; a later edit to another field, a raised sensitivity, a merged topic and an
//! owner's `Confirmed` stay. Registered in the `knowledge` group.

use super::super::{FullStore, T1, T2, T3, apply_ops};
use super::{one, update};
use crate::fixtures::{create, date, topic, ts};
use letopis_core::change::{ChangeOp, ItemPatch, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, Provenance};

mod levels;
pub use levels::*;

/// The user's first edit sets `Confirmed` with the title; undoing it takes the title
/// back but keeps the due edit and the `Confirmed` the second edit relies on.
pub async fn undo_of_an_owners_first_edit_keeps_confirmed_for_the_second(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let first = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call the dentist on Monday".into()),
                provenance: Some(Provenance::Confirmed),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    // The second edit: the due; the provenance is already `Confirmed`.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                due: Some(Some(date("2026-12-09"))),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(first.run), ts(T3)).await.unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.title, "Call the dentist",
        "the undone title comes back"
    );
    assert_eq!(after.due, Some(date("2026-12-09")), "the due edit stays");
    assert_eq!(after.provenance, Provenance::Confirmed);
}

/// Undoing a title change keeps a later edit to another field.
pub async fn undo_keeps_a_later_edit_to_another_field(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call the dentist on Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                body: Some("asks for Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T3)).await.unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.title, "Call the dentist",
        "the undone title comes back"
    );
    assert_eq!(after.body, "asks for Monday", "the later edit stays");
}

/// Undoing a topic merge keeps a later title edit.
pub async fn undo_of_a_topic_merge_keeps_a_later_title(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "Tagged", &["old-tag"]).await;
    let merge = apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::MergeTopics {
            from: vec![topic("old-tag")],
            into: topic("new-tag"),
            reason: "renamed".into(),
        }],
        T1,
    )
    .await;
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                title: Some("Retagged".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(merge.run), ts(T3)).await.unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(after.topics, vec![topic("old-tag")], "the merge comes back");
    assert_eq!(after.title, "Retagged", "the later title stays");
}

/// A text change undone at a later time re-lists the item for embedding: the undo
/// writes `updated_at` at the undo time, newer than the vector's.
pub async fn undo_of_a_text_change_lists_the_item_for_embedding(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "First text", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                body: Some("new text".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    s.set_embedding(id, "m1", "First text\nnew text", &[0.1, 0.2])
        .await
        .unwrap();
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let need = s.needs_embedding("m1", 10).await.unwrap();
    assert!(
        need.iter().any(|(item, _)| *item == id),
        "the undo re-lists the item: {need:?}"
    );
}

/// An edit made while the change is undone stays when the undo is redone: the redo
/// re-applies only the keys the change touched.
pub async fn redo_keeps_an_edit_made_while_undone(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call the dentist on Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    // The user edits another field while the undo stands.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                body: Some("asks for Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T3,
    )
    .await;
    // Redo the undo run: the title comes back, the body edit stays.
    let undo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.title, "Call the dentist on Monday",
        "the redo re-applies the title"
    );
    assert_eq!(
        after.body, "asks for Monday",
        "the edit made while undone stays"
    );
}

/// A later change to the same field blocks the whole undo and names it: both items of
/// the run stay as they are and no row is marked undone.
pub async fn undo_is_blocked_by_a_later_change_to_the_same_field_and_names_it(s: &impl FullStore) {
    let a = one(s, ItemKind::Task, "Adjust the antenna", &[]).await;
    let b = one(s, ItemKind::Note, "Camera upgrade", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![
            update(
                a,
                ItemPatch {
                    title: Some("Adjust the antenna pipe".into()),
                    ..ItemPatch::default()
                },
            ),
            update(
                b,
                ItemPatch {
                    title: Some("Camera upgrade kit".into()),
                    ..ItemPatch::default()
                },
            ),
        ],
        T1,
    )
    .await;
    // A later change to the same field of the first item only.
    let later = apply_ops(
        s,
        RunKind::User,
        vec![update(
            a,
            ItemPatch {
                title: Some("Adjust the antenna on Sunday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    let before_a = s.item(a).await.unwrap().unwrap();
    let before_b = s.item(b).await.unwrap().unwrap();
    let err = s.undo(UndoTarget::Run(run.run), ts(T3)).await.unwrap_err();
    let StoreError::Changed {
        later: Some(blocking),
        ..
    } = &err
    else {
        panic!("the undo is blocked and names it: {err:?}");
    };
    assert_eq!(blocking.run, later.run, "the later change is named");
    assert_eq!(
        s.item(a).await.unwrap().unwrap(),
        before_a,
        "the first item is unchanged"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap(),
        before_b,
        "the second item is unchanged"
    );
    let rows = s.run_changes(run.run).await.unwrap();
    assert!(
        rows.iter().all(|row| row.undone_at.is_none()),
        "no row is marked undone"
    );
    assert!(
        s.recent_runs(None, 20)
            .await
            .unwrap()
            .iter()
            .all(|r| r.kind != RunKind::Undo),
        "no undo run was written"
    );
}

/// Undoing a create is blocked by any later edit: the item stays as it is.
pub async fn undo_of_a_create_is_blocked_by_a_later_edit(s: &impl FullStore) {
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Task, "Buy a telescope", &[])],
        T1,
    )
    .await;
    let item = created.created(0).expect("created");
    let edit = apply_ops(
        s,
        RunKind::User,
        vec![update(
            item,
            ItemPatch {
                body: Some("the seller ships on Friday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    let before = s.item(item).await.unwrap().unwrap();
    let err = s
        .undo(UndoTarget::Run(created.run), ts(T3))
        .await
        .unwrap_err();
    let StoreError::Changed {
        later: Some(blocking),
        ..
    } = &err
    else {
        panic!("the undo is blocked: {err:?}");
    };
    assert_eq!(blocking.run, edit.run, "the later edit is named");
    assert_eq!(
        s.item(item).await.unwrap().unwrap(),
        before,
        "the item stays as it is"
    );
    assert!(
        s.recent_runs(None, 20)
            .await
            .unwrap()
            .iter()
            .all(|r| r.kind != RunKind::Undo),
        "no undo run was written"
    );
}

/// A later change that was undone does not block: the undo of the earlier change
/// succeeds.
pub async fn a_later_change_that_was_undone_does_not_block(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let first = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call on Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    let second = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call Tuesday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    // Undo the later change: the title is back to the first change's value.
    s.undo(UndoTarget::Run(second.run), ts(T3)).await.unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().title, "Call on Monday");
    // Undo the first change: the undone later change does not block.
    s.undo(UndoTarget::Run(first.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_eq!(s.item(id).await.unwrap().unwrap().title, "Call the dentist");
}

/// A redone later change blocks again: its row stands and touches the field.
pub async fn a_redone_later_change_blocks_again(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let first = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call on Monday".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    let second = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                title: Some("Call Tuesday".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(second.run), ts(T3)).await.unwrap();
    // Redo the undone change: undo its undo row.
    let undo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let u = s.run_changes(undo_run).await.unwrap().remove(0);
    s.undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.item(id).await.unwrap().unwrap().title,
        "Call Tuesday",
        "the redone change stands again"
    );
    // Undo the first change: the redone later change blocks again.
    let err = s
        .undo(UndoTarget::Run(first.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap_err();
    let StoreError::Changed {
        later: Some(blocking),
        ..
    } = &err
    else {
        panic!("the undo is blocked: {err:?}");
    };
    assert_eq!(blocking.run, second.run, "the redone change is named");
    assert_eq!(
        s.item(id).await.unwrap().unwrap().title,
        "Call Tuesday",
        "the newer work stays"
    );
}

/// A run that changed one field twice undoes whole: the two rows of one run are not a
/// clash with each other (the exclusion guard master already relies on).
pub async fn a_run_that_changed_one_field_twice_undoes_whole(s: &impl FullStore) {
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![
            update(
                id,
                ItemPatch {
                    title: Some("Call on Monday".into()),
                    ..ItemPatch::default()
                },
            ),
            update(
                id,
                ItemPatch {
                    title: Some("Call Tuesday".into()),
                    ..ItemPatch::default()
                },
            ),
        ],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(id).await.unwrap().unwrap().title,
        "Call the dentist",
        "the whole run comes off"
    );
}
