//! Contract: the `without_removed` query flag — the removed items are left out of the
//! read itself, before the limit.

use super::{one, update};
use crate::contract::{FullStore, T3, apply_ops};
use letopis_core::change::{ChangeOp, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::ItemQuery;

/// `without_removed` leaves the removed items out of the query itself, before the limit:
/// with `include_closed` the done and dropped ones stay, and the limit counts only what
/// is left — three removed items cannot fill a read of two.
pub async fn list_items_without_removed_counts_only_what_is_left(s: &impl FullStore) {
    let live = one(s, ItemKind::Task, "a live task", &[]).await;
    let done = one(s, ItemKind::Task, "a done task", &[]).await;
    let dropped = one(s, ItemKind::Task, "a dropped task", &[]).await;
    let mut removed = Vec::new();
    for _ in 0..3 {
        removed.push(one(s, ItemKind::Task, "a removed task", &[]).await);
    }
    apply_ops(
        s,
        RunKind::User,
        vec![
            update(
                done,
                ItemPatch {
                    status: Some(ItemStatus::Done),
                    ..Default::default()
                },
            ),
            update(
                dropped,
                ItemPatch {
                    status: Some(ItemStatus::Dropped),
                    ..Default::default()
                },
            ),
            ChangeOp::Remove {
                id: removed[0],
                reason: "test".into(),
            },
            ChangeOp::Remove {
                id: removed[1],
                reason: "test".into(),
            },
            ChangeOp::Remove {
                id: removed[2],
                reason: "test".into(),
            },
        ],
        T3,
    )
    .await;

    // Without the flag every closed item is in, the removed among them.
    let q = ItemQuery {
        include_closed: true,
        ..Default::default()
    };
    let all: Vec<ItemId> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect();
    assert!(
        all.contains(&live) && all.contains(&done) && all.contains(&dropped),
        "the closed ones are in"
    );
    assert!(
        removed.iter().all(|id| all.contains(id)),
        "the removed are in while the flag is off"
    );

    // With it: the removed are out, the done and dropped stay, and a limit of two counts
    // only what is left.
    let q = ItemQuery {
        include_closed: true,
        without_removed: true,
        limit: 2,
        ..Default::default()
    };
    let ids: Vec<ItemId> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect();
    assert_eq!(ids.len(), 2, "the limit counts only what is left");
    assert!(
        removed.iter().all(|id| !ids.contains(id)),
        "the removed are left out before the limit"
    );
    assert!(
        ids.iter()
            .all(|id| *id == live || *id == done || *id == dropped),
        "only the items that are left"
    );
}
