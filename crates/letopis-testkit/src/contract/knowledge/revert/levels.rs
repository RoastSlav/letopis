//! Contract: the protection keys under newer work: a raise undoes to `Normal`
//! alone, and a later edit protects it until that edit is undone.

use super::super::{one, update};
use crate::contract::{FullStore, T1, T2, T3, apply_ops};
use crate::fixtures::ts;
use letopis_core::change::{ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, Sensitivity};

/// A raise with no later content change undoes to `Normal`: a second patch naming the
/// value the item already has touches nothing and may stand.
pub async fn undo_of_a_raise_alone_restores_normal(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "Blood test results", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    // A patch naming the value the item already has touches nothing.
    apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.sensitivity,
        Sensitivity::Normal,
        "the raise undoes alone"
    );
}

/// A later edit protects the raise until that edit is undone: undo the edit, then the
/// raise — an undone later change protects nothing.
pub async fn undo_of_a_raise_keeps_sensitive_under_a_later_edit_until_that_is_undone(
    s: &impl FullStore,
) {
    let id = one(s, ItemKind::Note, "Blood test results", &[]).await;
    let raise = apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    let edit = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                body: Some("iron is low".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    // Undo the later edit; the raise stands untouched while it is gone.
    s.undo(UndoTarget::Run(edit.run), ts(T3)).await.unwrap();
    assert_eq!(
        s.item(id).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "the raise stands until it is undone"
    );
    // Undo the raise: an undone later change protects nothing.
    s.undo(UndoTarget::Run(raise.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.sensitivity,
        Sensitivity::Normal,
        "an undone later change protects nothing"
    );
    assert_eq!(after.body, "", "the undone edit is gone");
}

/// Undoing a title change keeps a sensitivity raised since.
pub async fn undo_of_a_title_keeps_a_later_raised_sensitivity(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "Blood test results", &[]).await;
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            id,
            ItemPatch {
                title: Some("Blood results".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T3)).await.unwrap();
    let after = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        after.title, "Blood test results",
        "the undone title comes back"
    );
    assert_eq!(
        after.sensitivity,
        Sensitivity::Sensitive,
        "the later raise stays"
    );
}
