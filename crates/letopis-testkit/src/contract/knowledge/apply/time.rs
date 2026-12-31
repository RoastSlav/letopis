//! Contract: the stores keep microseconds — a nanosecond time reads back
//! truncated, the same in both stores, through create, wake, undo and redo.

use super::super::update;
use crate::contract::{FullStore, apply_ops};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};

/// A nanosecond time reads back truncated everywhere: a dormant create stamps its
/// truncated times, a wake and its undo carry truncated times, and a redo of a
/// put-aside stamps the original row's truncated time — the same in both stores.
pub async fn nanosecond_times_read_back_truncated(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Candle kit for Maria");
    draft.dormant = true;
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        "2026-12-08T10:00:00.123456789Z",
    )
    .await;
    let id = created.created(0).expect("created");
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.created_at,
        ts("2026-12-08T10:00:00.123456Z"),
        "created_at truncated"
    );
    assert_eq!(
        item.updated_at,
        ts("2026-12-08T10:00:00.123456Z"),
        "updated_at truncated"
    );
    assert_eq!(
        item.dormant_since,
        Some(ts("2026-12-08T10:00:00.123456Z")),
        "dormant_since truncated"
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
        "2026-12-08T11:00:00.987654321Z",
    )
    .await;
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.updated_at,
        ts("2026-12-08T11:00:00.987654Z"),
        "the wake time truncated"
    );
    assert_eq!(item.dormant_since, None, "the wake clears the marker");

    let wake_row = wake.changes[0].change.expect("the wake writes a row");
    s.undo(
        UndoTarget::Change(wake_row),
        ts("2026-12-08T12:00:00.111111111Z"),
    )
    .await
    .unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(item.dormant, "the undo puts the item back to sleep");
    assert_eq!(
        item.dormant_since,
        Some(ts("2026-12-08T10:00:00.123456Z")),
        "the undo restores the truncated marker"
    );
    assert_eq!(
        item.updated_at,
        ts("2026-12-08T12:00:00.111111Z"),
        "the undo time truncated"
    );

    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                dormant: Some(false),
                ..ItemPatch::default()
            },
        )],
        "2026-12-08T13:00:00.222222222Z",
    )
    .await;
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
        "2026-12-08T14:00:00.333333333Z",
    )
    .await;
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.dormant_since,
        Some(ts("2026-12-08T14:00:00.333333Z")),
        "the put-aside stamps the truncated time"
    );
    let put_row = put.changes[0].change.expect("the put-aside writes a row");
    s.undo(
        UndoTarget::Change(put_row),
        ts("2026-12-08T15:00:00.444444444Z"),
    )
    .await
    .unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(!item.dormant, "the undo wakes it");
    assert_eq!(
        item.updated_at,
        ts("2026-12-08T15:00:00.444444Z"),
        "the undo time truncated"
    );

    // The redo: the newest undo run's row, undone again at a nanosecond time.
    let undo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let undo_row = s.run_changes(undo_run).await.unwrap().remove(0).id;
    s.undo(
        UndoTarget::Change(undo_row),
        ts("2026-12-08T16:00:00.555555555Z"),
    )
    .await
    .unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert!(item.dormant, "the redo puts it aside again");
    assert_eq!(
        item.dormant_since,
        Some(ts("2026-12-08T14:00:00.333333Z")),
        "the redo stamps the original row's truncated time"
    );
    assert_eq!(
        item.updated_at,
        ts("2026-12-08T16:00:00.555555Z"),
        "the redo time truncated"
    );
    assert_eq!(item.status, ItemStatus::Open, "the item is a live note");
}
