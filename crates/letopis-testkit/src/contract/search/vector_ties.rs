//! Equal-vector ties in the vector arm and `similar_items` — split out of [`super`] under R7.

use super::super::{FullStore, create_one};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::SearchQuery;

/// Equal vectors tie-break by the item's last update, newest first, then by the
/// higher id — in the vector arm of `search_items` and in `similar_items`, in
/// both stores alike.
pub async fn vector_ties_come_newest_first(s: &impl FullStore) {
    // The newer item is created first (the lower id), applied at a later time.
    let newer = create_one(s, ItemKind::Note, "Alpha", "2026-12-01T10:00:00Z").await;
    let older = create_one(s, ItemKind::Note, "Beta", "2026-06-01T10:00:00Z").await;
    let vector = [0.5_f32, 0.5];
    s.set_embedding(newer, "m1", "Alpha\n", &vector)
        .await
        .unwrap();
    s.set_embedding(older, "m1", "Beta\n", &vector)
        .await
        .unwrap();
    // The vector arm of `search_items` alone: the query matches no words.
    let query = SearchQuery {
        text: "nothing matches this".into(),
        embedding: Some(vector.to_vec()),
        limit: 10,
        ..Default::default()
    };
    let hits: Vec<ItemId> = s
        .search_items(&query)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![newer, older], "the vector arm: got {hits:?}");
    // `similar_items`: the same order.
    let found = s.similar_items(&vector, 0.0, 10).await.unwrap();
    let ids: Vec<ItemId> = found.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, vec![newer, older], "similar_items: got {ids:?}");

    // Equal times: the higher id comes first, in both surfaces.
    let first = create_one(s, ItemKind::Note, "Gamma", "2026-12-08T10:00:00Z").await;
    let second = create_one(s, ItemKind::Note, "Delta", "2026-12-08T10:00:00Z").await;
    s.set_embedding(first, "m1", "Gamma\n", &vector)
        .await
        .unwrap();
    s.set_embedding(second, "m1", "Delta\n", &vector)
        .await
        .unwrap();
    let hits: Vec<ItemId> = s
        .search_items(&query)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits[..2],
        [second, first][..],
        "equal times, the vector arm: got {hits:?}"
    );
    let found = s.similar_items(&vector, 0.0, 10).await.unwrap();
    let ids: Vec<ItemId> = found.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids[..2],
        [second, first][..],
        "equal times, similar_items: got {ids:?}"
    );
}
