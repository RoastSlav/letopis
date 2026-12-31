//! Contract: the Thing kind — something the user has. The shared helper `update`
//! lives in `super`; `apply_ops` and the time constants live in the contract root.

use super::super::{FullStore, T0, T1, T2, T3, apply_ops};
use super::update;
use crate::fixtures::ts;
use jiff::civil::Date;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::ItemQuery;

/// A Thing keeps its specs, price and dates; its status can move to `lent` and an
/// undo brings `owned` back; a `gone` thing closes like any other — on every store,
/// Postgres included.
pub async fn thing_round_trip(s: &impl FullStore) {
    let acquired = Date::new(2024, 5, 1).unwrap();
    let warranty = Date::new(2026, 5, 1).unwrap();
    let mut draft = ItemDraft::new(ItemKind::Thing, "The Pi 5");
    draft.body = "RAM: 8 GB\nCase: official".into();
    draft.price = Some("85 €".into());
    draft.acquired = Some(acquired);
    draft.warranty_until = Some(warranty);
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "said".into(),
        }],
        T0,
    )
    .await;
    let id = run.created(0).unwrap();
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(item.kind, ItemKind::Thing);
    assert_eq!(item.status, ItemStatus::Owned, "owned is the default");
    assert_eq!(item.body, "RAM: 8 GB\nCase: official", "the specs stay");
    assert_eq!(item.price.as_deref(), Some("85 €"));
    assert_eq!(item.acquired, Some(acquired));
    assert_eq!(item.warranty_until, Some(warranty));

    // The status moves to `lent` …
    let lent = apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                status: Some(ItemStatus::Lent),
                ..Default::default()
            },
        )],
        T1,
    )
    .await;
    assert_eq!(s.item(id).await.unwrap().unwrap().status, ItemStatus::Lent);

    // … and undoing that change brings `owned` back, dates and all.
    s.undo(UndoTarget::Run(lent.run), ts(T2)).await.unwrap();
    let back = s.item(id).await.unwrap().unwrap();
    assert_eq!(back.status, ItemStatus::Owned, "undo restores owned");
    assert_eq!(back.acquired, Some(acquired), "the dates survive");
    assert_eq!(back.warranty_until, Some(warranty));

    // A thing the user no longer has: `gone` closes it like
    // `done` closes a note — the default lists hide it on every store, and the
    // `include_closed` list still shows it.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            id,
            ItemPatch {
                status: Some(ItemStatus::Gone),
                ..Default::default()
            },
        )],
        T3,
    )
    .await;
    let live = s.list_items(&ItemQuery::default()).await.unwrap();
    assert!(
        !live.iter().any(|item| item.id == id),
        "the default list hides the gone thing"
    );
    let all = s
        .list_items(&ItemQuery {
            include_closed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        all.iter().any(|item| item.id == id),
        "the include_closed list shows the gone thing"
    );
}
