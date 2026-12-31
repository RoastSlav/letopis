//! the vector arm ranks an item by its newest vector of the query's dimension —
//! split out of [`super`] under R7.

use super::super::{FullStore, apply_ops, create_one};
use letopis_core::change::{ChangeOp, ItemPatch, RunKind};
use letopis_core::item::ItemKind;
use letopis_core::ports::SearchQuery;

/// The vector arm ranks an item by its **newest** vector of the query's dimension —
/// one rule, not two steps: A's old [1,0,0] vector (under m2, so a model-name order
/// does not give the answer) is superseded by [0,0,1] under m1 stored under a later
/// stamp, and B — edited after its 3-dimension vector, with a newer 2-dimension vector
/// of the new text under m2 — still ranks on its 3-dimension one, so B ([0.6,0.8,0])
/// comes before A and C, whose only vector has another dimension, is not in the arm.
pub async fn vector_search_uses_the_newest_vector_of_the_query_dimension(s: &impl FullStore) {
    let a = create_one(s, ItemKind::Note, "Gamma", "2026-12-08T10:00:00Z").await;
    let b = create_one(s, ItemKind::Note, "Delta", "2026-12-08T10:00:00Z").await;
    let c = create_one(s, ItemKind::Note, "Epsilon", "2026-12-08T10:00:00Z").await;
    // A's first vector, of the text as it stands; the store keeps it and the item
    // stops being listed for m2 — every vector below is checked stored the same way.
    s.set_embedding(a, "m2", "Gamma\n", &[1.0, 0.0, 0.0])
        .await
        .unwrap();
    assert!(
        !s.needs_embedding("m2", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == a),
        "the first vector is stored"
    );
    // A's body changes at a later apply time, so the next vector's stamp is newer.
    apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Update {
            id: a,
            patch: ItemPatch {
                body: Some("the body changed".into()),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await;
    // The newer vector, of the item's **new** text and another direction, under the
    // other model: the newest of the query's dimension, not the last model's.
    s.set_embedding(a, "m1", "Gamma\nthe body changed", &[0.0, 0.0, 1.0])
        .await
        .unwrap();
    assert!(
        !s.needs_embedding("m1", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == a),
        "the newer vector is stored"
    );
    // B's 3-dimension vector, stored before its edit: insertion order does not give
    // the expected ranking.
    s.set_embedding(b, "m1", "Delta\n", &[0.6, 0.8, 0.0])
        .await
        .unwrap();
    assert!(
        !s.needs_embedding("m1", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == b),
        "B's first vector is stored"
    );
    // B's body changes at a later time, and the new text gets a 2-dimension vector
    // under another model: the newest vector of **any** dimension is not B's 3-dimension
    // one, so an implementation that takes the newest and drops it when the dimension
    // differs would drop B here.
    apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Update {
            id: b,
            patch: ItemPatch {
                body: Some("the body changed too".into()),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2026-12-08T12:00:00Z",
    )
    .await;
    s.set_embedding(b, "m2", "Delta\nthe body changed too", &[0.5, 0.5])
        .await
        .unwrap();
    assert!(
        !s.needs_embedding("m2", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == b),
        "B's 2-dimension vector is stored"
    );
    // C's only vector, of another dimension.
    s.set_embedding(c, "m1", "Epsilon\n", &[1.0, 0.0])
        .await
        .unwrap();
    assert!(
        !s.needs_embedding("m1", 10)
            .await
            .unwrap()
            .iter()
            .any(|(item, _)| *item == c),
        "C's vector is stored"
    );
    // No item matches the query words, so only the vector arm ranks anything.
    let query = SearchQuery {
        text: "nothing matches this".into(),
        embedding: Some(vec![1.0, 0.0, 0.0]),
        limit: 10,
        ..Default::default()
    };
    let hits: Vec<_> = s
        .search_items(&query)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits,
        vec![b, a],
        "B ranks by its 3-dimension 0.6 vector, A by its newer 3-dimension 0.0 one; \
         C has no 3-dimension vector"
    );
}
