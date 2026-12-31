//! Contract: `dormant_since` — when an item was put aside. The stores stamp it
//! from `dormant` and the field-wise undo derives it; these tests run on both stores.

use super::super::super::{FullStore, T0, T1, T2, T3, apply_ops};
use super::super::{one, update};
use super::newest_undo_row;
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};

/// `dormant_since` marks when the item was put aside: a dormant create carries
/// its creation time, a patch that does not touch `dormant` keeps it, a wake clears it,
/// the undo of the wake restores the old value, its redo leaves the marker cleared, a
/// re-put-aside from awake takes the new time, and a remove leaves it alone.
pub async fn dormant_since_marks_when_an_item_was_put_aside(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Candle kit for Maria");
    draft.dormant = true;
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        T0,
    )
    .await;
    let id = created.created(0).expect("created");
    assert_eq!(
        s.item(id).await.unwrap().unwrap().dormant_since,
        Some(ts(T0)),
        "a dormant create carries its creation time"
    );

    apply_ops(
        s,
        RunKind::Filing,
        vec![update(
            id,
            ItemPatch {
                body: Some("wax and wick".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    assert_eq!(
        s.item(id).await.unwrap().unwrap().dormant_since,
        Some(ts(T0)),
        "a patch that does not touch dormant keeps the marker"
    );

    let wake = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                dormant: Some(false),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;
    let item = s.item(id).await.unwrap().unwrap();
    assert!(!item.dormant, "the wake lifts the flag");
    assert_eq!(item.dormant_since, None, "a wake clears the marker");

    let wake_row = wake.changes[0].change.expect("the wake writes a row");
    s.undo(UndoTarget::Change(wake_row), ts(T3)).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(item.dormant, "the undo puts the item back to sleep");
    assert_eq!(
        item.dormant_since,
        Some(ts(T0)),
        "the undo restores the old marker"
    );

    // The redo of the wake brings the cleared marker back: the re-applied wake lands
    // `dormant` on the awake side, so it stays `None`.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(!item.dormant, "the redo wakes it again");
    assert_eq!(
        item.dormant_since, None,
        "the redo of the wake leaves the marker cleared"
    );

    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                dormant: Some(true),
                ..ItemPatch::default()
            },
        )],
        "2026-12-08T15:00:00Z",
    )
    .await;
    assert_eq!(
        s.item(id).await.unwrap().unwrap().dormant_since,
        Some(ts("2026-12-08T15:00:00Z")),
        "a re-put-aside from awake takes the new time"
    );

    // A remove does not touch `dormant`: the marker stays through the remove and its
    // undo, which only brings the status back.
    let removed = apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Remove {
            id,
            reason: "test".into(),
        }],
        "2026-12-08T16:00:00Z",
    )
    .await;
    assert_eq!(
        s.item(id).await.unwrap().unwrap().dormant_since,
        Some(ts("2026-12-08T15:00:00Z")),
        "the remove leaves the marker"
    );
    let remove_row = removed.changes[0].change.expect("the remove writes a row");
    s.undo(UndoTarget::Change(remove_row), ts("2026-12-08T17:00:00Z"))
        .await
        .unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.status,
        ItemStatus::Open,
        "the undo brings the status back"
    );
    assert_eq!(
        item.dormant_since,
        Some(ts("2026-12-08T15:00:00Z")),
        "the remove's undo leaves the marker"
    );
}

/// A change that does not touch `dormant` keeps the marker through undo and redo: `dormant_since` is derived, never restored from the diff — it stays what
/// it was.
pub async fn undo_of_a_title_change_keeps_dormant_since(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Old idea");
    draft.dormant = true;
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        T0,
    )
    .await;
    let id = created.created(0).expect("created");
    let title_run = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                title: Some("A newer idea".into()),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    let title_row = title_run.changes[0]
        .change
        .expect("the title change writes a row");
    s.undo(UndoTarget::Change(title_row), ts(T2)).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(item.title, "Old idea", "the title goes back");
    assert!(item.dormant, "the title change leaves the flag");
    assert_eq!(
        item.dormant_since,
        Some(ts(T0)),
        "the marker stays through the undo"
    );

    // The redo leaves it alone too.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(item.title, "A newer idea", "the redo brings the title back");
    assert_eq!(
        item.dormant_since,
        Some(ts(T0)),
        "the marker stays through the redo"
    );
}

/// A redo of a put-aside gives the original time: the re-applied row stamps
/// `dormant_since` with the change's own time, not the redo's.
pub async fn redo_of_a_put_aside_gives_the_original_time(s: &impl FullStore) {
    let id = one(s, ItemKind::Note, "Candle kit", &[]).await;
    let put = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                dormant: Some(true),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    assert_eq!(
        s.item(id).await.unwrap().unwrap().dormant_since,
        Some(ts(T1)),
        "the put-aside stamps the change time"
    );
    let put_row = put.changes[0].change.expect("the put-aside writes a row");
    s.undo(UndoTarget::Change(put_row), ts(T2)).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(!item.dormant, "the undo wakes it");
    assert_eq!(item.dormant_since, None, "the undo wakes it and clears it");

    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(item.dormant, "the redo puts it aside again");
    assert_eq!(
        item.dormant_since,
        Some(ts(T1)),
        "the redo gives the original put-aside time"
    );
}
