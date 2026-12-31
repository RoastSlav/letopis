//! vectors of items raised to `Sensitive` go — every model's, in both
//! stores alike — and a `Sensitive` item takes no vector from `set_embedding`.

use super::super::{FullStore, apply_ops, create_one};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, Sensitivity};

/// Raising an item to `Sensitive` drops every vector of it: `similar_items`
/// stops finding it. Lowering it again leaves it out and `needs_embedding` lists it
/// for both models; storing it again finds it; undoing the lowering run raises it
/// again and the vector goes once more — the undo path drops it too.
pub async fn raising_an_item_drops_its_vector(s: &impl FullStore) {
    let item = create_one(
        s,
        ItemKind::Note,
        "Matter of health",
        "2026-12-08T10:00:00Z",
    )
    .await;
    // The item's own text, from the listing the embed job reads.
    let text = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .find(|(id, _)| *id == item)
        .expect("the item is listed")
        .1;
    s.set_embedding(item, "m1", &text, &[1.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(item, "m2", &text, &[1.0, 0.0])
        .await
        .unwrap();
    let query = [1.0, 0.0];
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    assert!(
        found.iter().any(|(id, _)| *id == item),
        "found while the item is normal"
    );

    // The raise: every model's vector goes.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await;
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    assert!(
        !found.iter().any(|(id, _)| *id == item),
        "the raise dropped the vectors"
    );

    // Lowered again: still no vector, and both models list it for embedding.
    let lowered = apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Normal),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2026-12-08T12:00:00Z",
    )
    .await;
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    assert!(
        !found.iter().any(|(id, _)| *id == item),
        "the vector stayed dropped after the lowering"
    );
    for model in ["m1", "m2"] {
        let need = s.needs_embedding(model, 10).await.unwrap();
        assert!(
            need.iter().any(|(id, _)| *id == item),
            "model {model} lists the item again"
        );
    }

    // Stored again: found.
    s.set_embedding(item, "m1", &text, &[1.0, 0.0])
        .await
        .unwrap();
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    assert!(
        found.iter().any(|(id, _)| *id == item),
        "found after storing again"
    );

    // Undoing the lowering run raises the item again: the vector goes.
    s.undo(UndoTarget::Run(lowered.run), ts("2026-12-08T13:00:00Z"))
        .await
        .unwrap();
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    assert!(
        !found.iter().any(|(id, _)| *id == item),
        "the undo dropped the vector again"
    );
}

/// `set_embedding` for a `Sensitive` item stores nothing and answers `Ok(())` — the
/// embed job may race a raise: `similar_items` does not return the item.
pub async fn a_sensitive_item_takes_no_vector(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Private details");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.body = "kept out of the embeddings".into();
    let private = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        "2026-12-08T10:00:00Z",
    )
    .await
    .created(0)
    .unwrap();
    // The item's own text, so the sensitivity guard is what refuses, not the
    // stale-text rule.
    let stored = s.item(private).await.unwrap().expect("the item");
    let text = format!("{}\n{}", stored.title, stored.body);
    s.set_embedding(private, "m1", &text, &[1.0, 0.0])
        .await
        .unwrap();
    let found = s.similar_items(&[1.0, 0.0], 0.5, 10).await.unwrap();
    assert!(
        !found.iter().any(|(id, _)| *id == private),
        "a sensitive item takes no vector"
    );
}
