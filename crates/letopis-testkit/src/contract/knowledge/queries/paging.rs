//! Contract: item queries that page — `offset` and `limit` over the newest-first list.

use super::one_at;
use crate::contract::{FullStore, T0, T1, T2, T3};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::ItemQuery;

/// Five notes filed one hour apart (oldest first), as their ids newest first.
async fn five_notes(s: &impl FullStore) -> Vec<ItemId> {
    let mut ids = Vec::new();
    for at in [T0, T1, T2, T3, "2026-12-08T14:00:00Z"] {
        ids.push(one_at(s, ItemKind::Note, &format!("note {at}"), &[], at).await);
    }
    ids.reverse();
    ids
}

/// `offset` skips the newest `offset` items; the rest come newest first.
pub async fn list_items_offset_skips_the_newest(s: &impl FullStore) {
    let newest_first = five_notes(s).await;
    let q = ItemQuery {
        offset: 2,
        ..Default::default()
    };
    let ids: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(ids, newest_first[2..], "the two newest are skipped");
}

/// Pages of two walk the five items: disjoint ids, their union is all five,
/// each page newest first.
pub async fn list_items_offset_and_limit_page_without_overlap(s: &impl FullStore) {
    let newest_first = five_notes(s).await;
    let mut seen: Vec<ItemId> = Vec::new();
    for offset in [0, 2, 4] {
        let q = ItemQuery {
            offset,
            limit: 2,
            ..Default::default()
        };
        let page: Vec<_> = s
            .list_items(&q)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        let end = (offset + 2).min(newest_first.len() as u32) as usize;
        assert_eq!(
            page,
            newest_first[offset as usize..end],
            "the page at offset {offset}"
        );
        seen.extend(page);
    }
    seen.sort();
    let mut all = newest_first.clone();
    all.sort();
    assert_eq!(seen, all, "the pages together hold every item once");
}

/// An `offset` past the last item is empty, not an error.
pub async fn offset_past_the_end_is_empty(s: &impl FullStore) {
    five_notes(s).await;
    let q = ItemQuery {
        offset: 10,
        limit: 2,
        ..Default::default()
    };
    assert!(s.list_items(&q).await.unwrap().is_empty());
}
