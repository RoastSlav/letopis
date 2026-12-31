//! Contract: search and embeddings.

use super::{FullStore, apply_ops, create_one};
use crate::fixtures::{create, text_capture, ts};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::SearchQuery;

mod closed;
pub use closed::search_hides_closed_items_unless_asked;
mod list_filters;
pub use list_filters::{
    search_normal_only_skips_sensitive, search_topic_filter_narrows,
    search_without_removed_leaves_removed_out,
};
mod old_text;
pub use old_text::a_vector_of_old_text_is_not_stored;
mod sensitive_vectors;
pub use sensitive_vectors::{a_sensitive_item_takes_no_vector, raising_an_item_drops_its_vector};
mod vector_pick;
pub use vector_pick::vector_search_uses_the_newest_vector_of_the_query_dimension;
mod vector_ties;
pub use vector_ties::vector_ties_come_newest_first;

fn q(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        limit: 10,
        ..Default::default()
    }
}

/// Words in titles and bodies match, including short names like "LG" and "G3".
pub async fn text_search_keeps_short_names(s: &impl FullStore) {
    let hp = create_one(
        s,
        ItemKind::Note,
        "LG NeatStack 600 G3 Mini specs",
        "2026-12-08T10:00:00Z",
    )
    .await;
    let lenovo = create_one(
        s,
        ItemKind::Intention,
        "Lenovo M900 Tiny",
        "2026-12-08T10:00:00Z",
    )
    .await;
    create_one(s, ItemKind::Note, "Vidin museum", "2026-12-08T10:00:00Z").await;
    let hits: Vec<_> = s
        .search_items(&q("LG"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![hp]);
    let hits: Vec<_> = s
        .search_items(&q("g3"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![hp], "case-insensitive");
    let hits: Vec<_> = s
        .search_items(&q("lenovo tiny"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits.first(), Some(&lenovo));
    assert!(s.search_items(&q("telescope")).await.unwrap().is_empty());
}

/// Kinds narrow results; closed items are left out unless asked for.
pub async fn search_filters(s: &impl FullStore) {
    let note = create_one(s, ItemKind::Note, "Rack notes", "2026-12-08T10:00:00Z").await;
    let want = create_one(s, ItemKind::Intention, "Open rack", "2026-12-08T10:00:00Z").await;
    let mut query = q("rack");
    query.kinds = vec![ItemKind::Intention];
    let hits: Vec<_> = s
        .search_items(&query)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![want]);
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: note,
            reason: "x".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await;
    let hits: Vec<_> = s
        .search_items(&q("rack"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![want]);
    let mut query = q("rack");
    query.include_closed = true;
    assert_eq!(s.search_items(&query).await.unwrap().len(), 2);
}

/// Items without a vector (or changed since) need one; storing it clears that.
pub async fn embeddings_lifecycle(s: &impl FullStore) {
    let a = create_one(s, ItemKind::Note, "First", "2026-12-08T10:00:00Z").await;
    let b = create_one(s, ItemKind::Note, "Second", "2026-12-08T10:00:00Z").await;
    let need: Vec<_> = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.0)
        .collect();
    assert_eq!(need.len(), 2);
    assert!(need.contains(&a) && need.contains(&b));
    s.set_embedding(a, "m1", "First\n", &[1.0, 0.0])
        .await
        .unwrap();
    let need = s.needs_embedding("m1", 10).await.unwrap();
    assert_eq!(need.iter().map(|x| x.0).collect::<Vec<_>>(), vec![b]);
    assert!(need[0].1.contains("Second"));
    assert_eq!(
        s.needs_embedding("m2", 10).await.unwrap().len(),
        2,
        "per model"
    );
    // Changing the item after it was embedded makes it stale.
    apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Update {
            id: a,
            patch: ItemPatch {
                body: Some("new details".into()),
                ..Default::default()
            },
            reason: "x".into(),
        }],
        "2099-01-01T00:00:00Z",
    )
    .await;
    let need: Vec<_> = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.0)
        .collect();
    assert!(need.contains(&a));
}

/// `Sensitive` items never appear in `needs_embedding`: their text must not reach the
/// embeddings endpoint.
pub async fn embeddings_skip_sensitive(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Private details");
    draft.sensitivity = Sensitivity::Sensitive;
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
    let public = create_one(s, ItemKind::Note, "Public note", "2026-12-08T10:00:00Z").await;
    let need: Vec<_> = s
        .needs_embedding("m1", 10)
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.0)
        .collect();
    assert_eq!(need, vec![public], "only the normal item needs a vector");
    assert!(!need.contains(&private));
}

/// With a query vector, the closest item (cosine) comes first even without word matches.
pub async fn vector_search_ranks_closest_first(s: &impl FullStore) {
    let near = create_one(s, ItemKind::Note, "Alpha", "2026-12-08T10:00:00Z").await;
    let far = create_one(s, ItemKind::Note, "Beta", "2026-12-08T10:00:00Z").await;
    s.set_embedding(near, "m1", "Alpha\n", &[0.9, 0.1, 0.0])
        .await
        .unwrap();
    s.set_embedding(far, "m1", "Beta\n", &[0.0, 0.1, 0.9])
        .await
        .unwrap();
    let query = SearchQuery {
        text: "nothing matches this".into(),
        embedding: Some(vec![1.0, 0.0, 0.0]),
        limit: 10,
        ..Default::default()
    };
    let hits = s.search_items(&query).await.unwrap();
    assert_eq!(hits.first().map(|h| h.item), Some(near));
}

/// Reciprocal rank fusion, with crafted scores: a strong keyword hit and a
/// strong vector hit both reach the top, and neither side's raw score scale dominates.
/// The keyword item's vector is far from the query (similarity 0), the vector item has no
/// word match, and two fillers sit between them on the vector arm only — under a raw
/// score sum the fillers (similarity 0.7 and 0.4) would outscore the keyword item and
/// push it out of the top two.
pub async fn rrf_fusion_mixes_the_arms(s: &impl FullStore) {
    let keyword = create_one(
        s,
        ItemKind::Note,
        "Compact telescope",
        "2026-12-08T10:00:00Z",
    )
    .await;
    let vector = create_one(s, ItemKind::Note, "Home gym plan", "2026-12-08T10:00:00Z").await;
    let filler_a = create_one(s, ItemKind::Note, "Garage shelf", "2026-12-08T10:00:00Z").await;
    let filler_b = create_one(s, ItemKind::Note, "Attic box", "2026-12-08T10:00:00Z").await;
    s.set_embedding(keyword, "m1", "Compact telescope\n", &[0.0, 1.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(vector, "m1", "Home gym plan\n", &[1.0, 0.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(filler_a, "m1", "Garage shelf\n", &[0.7, 0.7, 0.0])
        .await
        .unwrap();
    s.set_embedding(filler_b, "m1", "Attic box\n", &[0.4, 0.9, 0.0])
        .await
        .unwrap();
    let query = SearchQuery {
        text: "telescope".into(),
        embedding: Some(vec![1.0, 0.0, 0.0]),
        limit: 10,
        ..Default::default()
    };
    let hits = s.search_items(&query).await.unwrap();
    let order: Vec<ItemId> = hits.iter().map(|h| h.item).collect();
    assert_eq!(order.len(), 4, "all four items are found by one arm each");
    let top_two: Vec<ItemId> = order.iter().take(2).copied().collect();
    assert!(
        top_two.contains(&keyword),
        "the strong keyword hit reaches the top, got {order:?}"
    );
    assert!(
        top_two.contains(&vector),
        "the strong vector hit reaches the top, got {order:?}"
    );
}

/// The date window: `since` (at or after) and `until` (before) filter on
/// the item's own update time, in both stores alike.
pub async fn search_date_window(s: &impl FullStore) {
    let old = create_one(s, ItemKind::Note, "Old import", "2026-10-01T10:00:00Z").await;
    let fresh = create_one(s, ItemKind::Note, "Fresh import", "2026-12-07T10:00:00Z").await;
    let hits: Vec<ItemId> = s
        .search_items(&SearchQuery {
            text: "import".into(),
            limit: 10,
            since: Some(ts("2026-11-30T00:00:00Z")),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![fresh], "since keeps the fresh item only");
    let hits: Vec<ItemId> = s
        .search_items(&SearchQuery {
            text: "import".into(),
            limit: 10,
            until: Some(ts("2026-11-01T00:00:00Z")),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits, vec![old], "until keeps the older item only");
    let hits = s
        .search_items(&SearchQuery {
            text: "import".into(),
            limit: 10,
            since: Some(ts("2026-11-30T00:00:00Z")),
            until: Some(ts("2026-12-01T00:00:00Z")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(hits.is_empty(), "a window between the two keeps neither");
}

/// The date window filters on the item's newest **stated** time: any
/// capture said in the window matches, and the apply time (`updated_at`) decides only
/// for items with no captures at all. An import said in the past and filed later
/// matches the window its capture says — the apply time is not the stated time.
pub async fn search_window_uses_stated_time(s: &impl FullStore) {
    // A capture said 2026-12-05 (Saturday of last week), saved (and the item filed)
    // at 2026-12-08 — the apply time is outside any last-week window.
    let cap = s
        .save_capture(
            text_capture("imported the telescope notes", ts("2026-12-05T10:00:00Z")),
            ts("2026-12-08T09:00:00Z"),
        )
        .await
        .unwrap();
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: Some(cap.id),
        ops: vec![create(ItemKind::Note, "Telescope import", &[])],
        role: None,
        model: None,
    };
    let id = s
        .apply(set, ts("2026-12-08T09:00:00Z"))
        .await
        .unwrap()
        .created(0)
        .unwrap();

    // The window holds the capture's said time, not the apply time.
    let hits: Vec<ItemId> = s
        .search_items(&SearchQuery {
            text: "import".into(),
            limit: 10,
            since: Some(ts("2026-11-30T00:00:00Z")),
            until: Some(ts("2026-12-06T00:00:00Z")),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits,
        vec![id],
        "the stated time is the capture's said_at, not the apply time"
    );

    // A window after the capture's said time keeps nothing: the item has a capture,
    // so its apply time (2026-12-08) does not rescue it.
    let hits = s
        .search_items(&SearchQuery {
            text: "import".into(),
            limit: 10,
            since: Some(ts("2026-12-06T00:00:00Z")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(hits.is_empty(), "the apply time is not the stated time");
}

/// Equal ranks tie-break by the item's last update, newest first — and equal
/// times by the higher id: the memory store's order, in both stores alike.
pub async fn search_ties_come_newest_first(s: &impl FullStore) {
    // The newer item is created first (the lower id) and applied at a later
    // time: its time decides, not its id.
    let newer = create_one(
        s,
        ItemKind::Note,
        "Telescope plan B",
        "2026-12-01T10:00:00Z",
    )
    .await;
    let older = create_one(
        s,
        ItemKind::Note,
        "Telescope plan A",
        "2026-06-01T10:00:00Z",
    )
    .await;
    let hits: Vec<ItemId> = s
        .search_items(&q("telescope plan"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits,
        vec![newer, older],
        "the newer item's time decides, got {hits:?}"
    );

    // Equal times: the higher id comes first.
    let first = create_one(s, ItemKind::Note, "Bike chain aaa", "2026-12-08T10:00:00Z").await;
    let second = create_one(s, ItemKind::Note, "Bike chain bbb", "2026-12-08T10:00:00Z").await;
    let hits: Vec<ItemId> = s
        .search_items(&q("bike chain"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits,
        vec![second, first],
        "equal times: the higher id first, got {hits:?}"
    );
}

/// `similar_items`: only items at or above the floor come back, best first; a removed item
/// never; an item whose only vector has another dimension never; `limit` is respected.
pub async fn similar_items_applies_floor_and_filters(s: &impl FullStore) {
    let best = create_one(s, ItemKind::Note, "Best", "2026-12-08T10:00:00Z").await;
    let mid = create_one(s, ItemKind::Note, "Mid", "2026-12-08T10:00:00Z").await;
    let low = create_one(s, ItemKind::Note, "Low", "2026-12-08T10:00:00Z").await;
    let gone = create_one(s, ItemKind::Note, "Gone", "2026-12-08T10:00:00Z").await;
    let other_dims = create_one(s, ItemKind::Note, "Other", "2026-12-08T10:00:00Z").await;
    let done = create_one(s, ItemKind::Task, "Done", "2026-12-08T10:00:00Z").await;
    let dropped = create_one(s, ItemKind::Task, "Dropped", "2026-12-08T10:00:00Z").await;
    for (id, title, status) in [
        (done, "Done", ItemStatus::Done),
        (dropped, "Dropped", ItemStatus::Dropped),
    ] {
        s.set_embedding(id, "m1", &format!("{title}\n"), &[1.0, 0.0, 0.0])
            .await
            .unwrap();
        apply_ops(
            s,
            RunKind::User,
            vec![ChangeOp::Update {
                id,
                patch: ItemPatch {
                    status: Some(status),
                    ..Default::default()
                },
                reason: "x".into(),
            }],
            "2026-12-08T10:30:00Z",
        )
        .await;
    }
    s.set_embedding(best, "m1", "Best\n", &[1.0, 0.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(mid, "m1", "Mid\n", &[0.8, 0.6, 0.0])
        .await
        .unwrap();
    s.set_embedding(low, "m1", "Low\n", &[0.2, 0.98, 0.0])
        .await
        .unwrap();
    s.set_embedding(gone, "m1", "Gone\n", &[1.0, 0.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(other_dims, "m2", "Other\n", &[1.0, 0.0])
        .await
        .unwrap();
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: gone,
            reason: "x".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await;
    let query = [1.0, 0.0, 0.0];
    let found = s.similar_items(&query, 0.5, 10).await.unwrap();
    let ids: Vec<_> = found.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids,
        vec![best, mid],
        "floor, best first, no removed or odd dims"
    );
    assert!((found[0].1 - 1.0).abs() < 1e-4);
    assert!((found[1].1 - 0.8).abs() < 1e-4);
    let limited = s.similar_items(&query, 0.0, 1).await.unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].0, best);
    assert!(s.similar_items(&query, 0.99999, 10).await.unwrap().len() == 1);
    assert!(
        s.similar_items(&[0.0, 0.0, 1.0], 0.5, 10)
            .await
            .unwrap()
            .is_empty()
    );
}
