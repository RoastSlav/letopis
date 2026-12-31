//! the vector of old text is not stored — split out of [`super`] under R7.

use super::super::{FullStore, apply_ops, create_one};
use letopis_core::change::{ChangeOp, ItemPatch, RunKind};
use letopis_core::item::ItemKind;

/// a vector of old text is not stored — the embed job reads the item's text,
/// an edit changes the title, and the vector of the old text is refused: the item
/// stays listed for a fresh embedding, and the vector of the current text stores.
pub async fn a_vector_of_old_text_is_not_stored(s: &impl FullStore) {
    let id = create_one(s, ItemKind::Note, "First", "2026-12-08T10:00:00Z").await;
    let old_text = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .find(|(item, _)| *item == id)
        .expect("the item is listed")
        .1;
    // An edit after the read changes the title.
    apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                title: Some("Second".into()),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await;
    // The vector of the old text is not stored.
    s.set_embedding(id, "m1", &old_text, &[1.0, 0.0])
        .await
        .unwrap();
    assert!(
        s.similar_items(&[1.0, 0.0], 0.5, 10)
            .await
            .unwrap()
            .is_empty(),
        "the vector of the old text is not stored"
    );
    assert!(
        s.needs_embedding("m1", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == id),
        "the item stays listed"
    );
    // The vector of the current text stores.
    let new_text = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .find(|(item, _)| *item == id)
        .expect("the item is still listed")
        .1;
    s.set_embedding(id, "m1", &new_text, &[1.0, 0.0])
        .await
        .unwrap();
    let found = s.similar_items(&[1.0, 0.0], 0.5, 10).await.unwrap();
    assert_eq!(
        found.iter().map(|(item, _)| *item).collect::<Vec<_>>(),
        vec![id],
        "the vector of the new text is stored"
    );
    assert!(
        !s.needs_embedding("m1", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == id),
        "the stored vector clears the need"
    );
}
