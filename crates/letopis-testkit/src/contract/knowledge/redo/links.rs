//! Contract: what redo does to the links a run added: the redo itself
//! revives them, and a link another run added meanwhile is left as it is. Registered
//! in the `knowledge` group through [`super`].

use super::super::super::{FullStore, T1, T2, apply_ops};
use super::newest_undo_run;
use crate::fixtures::{create, ts};
use letopis_core::change::{ChangeOp, ItemRef, Relation, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};

/// Undoing an undo of a run brings its items and the link between them back: the redo itself revives the link; undoing the run again takes the
/// items and the link away.
pub async fn redo_of_a_run_brings_back_its_items_and_the_link_between_them(s: &impl FullStore) {
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![
            create(ItemKind::Task, "Buy a telescope", &[]),
            create(ItemKind::Note, "Camera upgrade", &[]),
            ChangeOp::Link {
                from: ItemRef::New(0),
                to: ItemRef::New(1),
                relation: Relation::About,
                reason: "the note is about it".into(),
            },
        ],
        T1,
    )
    .await;
    let a = run.created(0).expect("the first create");
    let b = run.created(1).expect("the second create");
    // Undo the run: both items removed, the link gone.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert!(s.links(a).await.unwrap().is_empty());
    // Redo the undo run: the items come back and the redo itself revives the link.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-08T14:00:00Z"),
    )
    .await
    .unwrap();
    assert_ne!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the first item is back"
    );
    assert_ne!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the second item is back"
    );
    assert!(
        s.links(a).await.unwrap().iter().any(|link| link.to == b),
        "the link between them is live"
    );
    // Undo the run again: both items removed, the link gone.
    s.undo(UndoTarget::Run(run.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert!(s.links(a).await.unwrap().is_empty());
}

/// A redo whose link another run has added meanwhile succeeds: the link
/// is already live — the redo leaves it as it is, never refuses, and both items
/// come back.
pub async fn a_redo_whose_link_a_new_run_added_succeeds(s: &impl FullStore) {
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![
            create(ItemKind::Task, "Buy a telescope", &[]),
            create(ItemKind::Note, "Camera upgrade", &[]),
            ChangeOp::Link {
                from: ItemRef::New(0),
                to: ItemRef::New(1),
                relation: Relation::About,
                reason: "the note is about it".into(),
            },
        ],
        T1,
    )
    .await;
    let a = run.created(0).expect("the first create");
    let b = run.created(1).expect("the second create");
    // Undo the run: both items removed, the link gone.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert!(s.links(a).await.unwrap().is_empty());
    // Another run adds the same link meanwhile.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Link {
            from: ItemRef::Existing(a),
            to: ItemRef::Existing(b),
            relation: Relation::About,
            reason: "added meanwhile".into(),
        }],
        T2,
    )
    .await;
    // Redo the undo run: it succeeds — the live link is left as it is.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-08T14:00:00Z"),
    )
    .await
    .unwrap();
    assert_ne!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the first item is back"
    );
    assert_ne!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the second item is back"
    );
    assert!(
        s.links(a).await.unwrap().iter().any(|link| link.to == b),
        "the link stays live"
    );
}
