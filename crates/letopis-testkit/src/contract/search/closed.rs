//! closed items stay out of the default search — split out of [`super`] under R7.

use super::super::{FullStore, apply_ops, create_one};
use letopis_core::change::{ChangeOp, ItemPatch, RunKind};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::SearchQuery;

/// Closed items stay out of the default search and come back only with
/// `include_closed`: a live note, a done task, a dropped task and a removed
/// note, all matching the word — the default search returns only the live one.
pub async fn search_hides_closed_items_unless_asked(s: &impl FullStore) {
    let live = create_one(s, ItemKind::Note, "Кегельбан живой", "2026-12-08T10:00:00Z").await;
    let done = create_one(
        s,
        ItemKind::Task,
        "Кегельбан сделанный",
        "2026-12-08T10:00:00Z",
    )
    .await;
    let dropped = create_one(
        s,
        ItemKind::Task,
        "Кегельбан брошенный",
        "2026-12-08T10:00:00Z",
    )
    .await;
    let removed = create_one(
        s,
        ItemKind::Note,
        "Кегельбан удалённый",
        "2026-12-08T10:00:00Z",
    )
    .await;
    for (id, status) in [
        (done, ItemStatus::Done),
        (dropped, ItemStatus::Dropped),
        (removed, ItemStatus::Removed),
    ] {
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
            "2026-12-08T11:00:00Z",
        )
        .await;
    }
    let hits: Vec<_> = s
        .search_items(&query("кегельбан"))
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(
        hits,
        vec![live],
        "the default search hides done, dropped and removed"
    );
    let mut ask = query("кегельбан");
    ask.include_closed = true;
    let hits: Vec<_> = s
        .search_items(&ask)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.item)
        .collect();
    assert_eq!(hits.len(), 4, "include_closed brings all four back");
    for id in [live, done, dropped, removed] {
        assert!(hits.contains(&id), "include_closed keeps the item {id}");
    }
}

/// A word query, limit 10.
fn query(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        limit: 10,
        ..Default::default()
    }
}
