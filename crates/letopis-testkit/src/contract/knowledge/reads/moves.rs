//! The project-move scan.

use super::super::super::{FullStore, T0, T1, T2, apply_ops};
use super::super::{one, update};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;

/// `moves_since` reads the change log — the not-undone
/// `Update` rows whose before-image names one of the projects, since `since`, oldest
/// first, bounded. Creates, rows of other items, a move *into* a project (its
/// before-image names the old one) and rows before `since` do not come back; an
/// undone move does not either.
pub async fn moves_since_reads_move_rows(s: &impl FullStore) {
    // Two projects, a child in each.
    let a = one(s, ItemKind::Project, "Project A", &[]).await;
    let b = one(s, ItemKind::Project, "Project B", &[]).await;
    let mut child_a = ItemDraft::new(ItemKind::Task, "Child of A");
    child_a.project = Some(ItemRef::Existing(a));
    let child_a = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft: child_a,
            reason: "test".into(),
        }],
        T1,
    )
    .await
    .created(0)
    .expect("created");
    let mut child_b = ItemDraft::new(ItemKind::Task, "Child of B");
    child_b.project = Some(ItemRef::Existing(b));
    let child_b = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft: child_b,
            reason: "test".into(),
        }],
        T1,
    )
    .await
    .created(0)
    .expect("created");

    // child_a leaves A; child_b moves into A (its before-image names B).
    let move_run = apply_ops(
        s,
        RunKind::User,
        vec![update(
            child_a,
            ItemPatch {
                project: Some(None),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            child_b,
            ItemPatch {
                project: Some(Some(ItemRef::Existing(a))),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    // An unrelated touch on a standalone item: no project in its before-image.
    let other = one(s, ItemKind::Task, "Unrelated", &[]).await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![update(
            other,
            ItemPatch {
                title: Some("Unrelated v2".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;

    // A's move: child_a leaving A. The move *into* A is not A's (its before names B).
    let moves = s.moves_since(&[a], ts(T0), 10).await.unwrap();
    assert_eq!(moves.len(), 1, "only the move out of A: {moves:?}");
    assert_eq!(moves[0].item, Some(child_a));
    // The set of both projects: the move out of A and the move out of B.
    let moves = s.moves_since(&[a, b], ts(T0), 10).await.unwrap();
    let items: Vec<ItemId> = moves.iter().filter_map(|m| m.item).collect();
    assert_eq!(items.len(), 2, "both moves: {items:?}");
    assert!(items.contains(&child_a) && items.contains(&child_b));
    // `since` is inclusive: the move at T2 comes back at T2, not after it.
    assert_eq!(s.moves_since(&[a], ts(T2), 10).await.unwrap().len(), 1);
    assert!(
        s.moves_since(&[a], ts("2026-12-08T13:00:00Z"), 10)
            .await
            .unwrap()
            .is_empty()
    );
    // The limit bounds the read.
    assert_eq!(s.moves_since(&[a, b], ts(T0), 1).await.unwrap().len(), 1);
    // An undone move is as if it never happened.
    s.undo(UndoTarget::Run(move_run.run), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    assert!(
        s.moves_since(&[a], ts(T0), 10).await.unwrap().is_empty(),
        "the undone move is out"
    );
}
