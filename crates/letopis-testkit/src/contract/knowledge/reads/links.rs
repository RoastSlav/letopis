//! The batched link read.

use super::super::super::{FullStore, T1, T2, T3, apply_ops};
use super::super::one;
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ItemRef, Relation, RunKind, UndoTarget};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::LinkInfo;

/// The batched link read: every current
/// link with either end in `items`, each once — a link between two asked items is
/// one row, not one per end — in created order (b—c created first, a—b after, so an
/// order by ids alone would reverse them); an undone (removed) link, an unknown
/// item and an empty list give nothing.
pub async fn links_of_returns_each_current_link_once(s: &impl FullStore) {
    let a = one(s, ItemKind::Note, "a", &[]).await;
    let b = one(s, ItemKind::Note, "b", &[]).await;
    let c = one(s, ItemKind::Note, "c", &[]).await;
    // b—c first (T1), then a—b (T2): the created order is the reverse of what
    // an order by ids would give (a was filed before b, so a—b sorts first by id).
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Link {
            from: ItemRef::Existing(b),
            to: ItemRef::Existing(c),
            relation: Relation::For,
            reason: "test".into(),
        }],
        T1,
    )
    .await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Link {
            from: ItemRef::Existing(a),
            to: ItemRef::Existing(b),
            relation: Relation::About,
            reason: "test".into(),
        }],
        T2,
    )
    .await;
    // A link between two asked items whose run is undone: the link goes away.
    let gone = apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Link {
            from: ItemRef::Existing(a),
            to: ItemRef::Existing(c),
            relation: Relation::About,
            reason: "test".into(),
        }],
        T3,
    )
    .await;
    s.undo(UndoTarget::Run(gone.run), ts(T3)).await.unwrap();

    // Both asked items' links, each once, in created order: b—c (T1), then a—b (T2).
    assert_eq!(
        s.links_of(&[a, b]).await.unwrap(),
        vec![
            LinkInfo {
                relation: Relation::For,
                from: b,
                to: c
            },
            LinkInfo {
                relation: Relation::About,
                from: a,
                to: b
            },
        ],
        "each current link once, in created order"
    );
    // Only `c` asked: b—c comes back; the undone a—c — which also touches `c` —
    // stays out.
    assert_eq!(
        s.links_of(&[c]).await.unwrap(),
        vec![LinkInfo {
            relation: Relation::For,
            from: b,
            to: c
        }],
        "the undone link stays out"
    );
    // An unknown item has no links; an empty list reads as no rows.
    assert!(s.links_of(&[ItemId::new()]).await.unwrap().is_empty());
    assert!(s.links_of(&[]).await.unwrap().is_empty());
}
