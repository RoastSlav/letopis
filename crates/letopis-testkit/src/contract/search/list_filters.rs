//! The list filters of `SearchQuery`: `topic`, `without_removed` and
//! `normal_only` narrow both search parts before the limit, in both stores alike.

use super::FullStore;
use super::{apply_ops, create_one};
use crate::fixtures::{create, topic};
use letopis_core::change::{ChangeOp, ItemDraft, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::SearchQuery;

fn q(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.into(),
        limit: 10,
        ..Default::default()
    }
}

/// The ids of a hit list, in the order asked.
fn ids(hits: Vec<letopis_core::ports::SearchHit>) -> Vec<ItemId> {
    hits.into_iter().map(|hit| hit.item).collect()
}

/// File one note with `topics` at `at`; its id.
async fn filed_note(s: &impl FullStore, title: &str, topics: &[&str], at: &str) -> ItemId {
    apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Note, title, topics)],
        at,
    )
    .await
    .created(0)
    .unwrap()
}

/// `topic` keeps the items of that topic only, in the text part and in
/// the vector part alike — and before the limit, so the newest item cannot
/// crowd the filtered one out of a capped arm.
pub async fn search_topic_filter_narrows(s: &impl FullStore) {
    let kitchen = filed_note(s, "Kitchen note", &["kitchen"], "2026-12-08T10:00:00Z").await;
    let car = filed_note(s, "Kitchen car note", &["car"], "2026-12-08T11:00:00Z").await;
    assert_eq!(ids(s.search_items(&q("note")).await.unwrap()).len(), 2);
    let mut query = q("note");
    query.topic = Some(topic("kitchen"));
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kitchen],
        "the topic keeps its item only"
    );
    // Before the limit: `car` is the newest match, but the topic filter stands
    // first, so the capped arm still holds `kitchen`.
    let mut query = q("note");
    query.topic = Some(topic("kitchen"));
    query.limit = 1;
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kitchen],
        "the topic filter stands before the limit"
    );
    // The vector part carries the filter too: with no word match, the closest
    // item alone would come back without it.
    s.set_embedding(kitchen, "m1", "Kitchen note\n", &[1.0, 0.0])
        .await
        .unwrap();
    s.set_embedding(car, "m1", "Kitchen car note\n", &[0.9, 0.1])
        .await
        .unwrap();
    let query = SearchQuery {
        text: "nothing matches this".into(),
        embedding: Some(vec![1.0, 0.0]),
        topic: Some(topic("kitchen")),
        limit: 10,
        ..Default::default()
    };
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kitchen],
        "the vector part carries the topic filter"
    );
}

/// `without_removed` leaves the removed items out even when the closed
/// ones are asked for — the search never lists what the list never lists.
pub async fn search_without_removed_leaves_removed_out(s: &impl FullStore) {
    let kept = create_one(s, ItemKind::Note, "Gone note", "2026-12-08T10:00:00Z").await;
    let removed = create_one(
        s,
        ItemKind::Note,
        "Gone note removed",
        "2026-12-08T11:00:00Z",
    )
    .await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: removed,
            reason: "x".into(),
        }],
        "2026-12-08T12:00:00Z",
    )
    .await;
    let mut query = q("note");
    query.include_closed = true;
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()).len(),
        2,
        "the default keeps the removed one, like today"
    );
    query.without_removed = true;
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kept],
        "without_removed leaves the removed item out"
    );
    // Before the limit: the removed item is the newer match, so a cap of one
    // holds it unless the filter stands first.
    let mut query = q("note");
    query.include_closed = true;
    query.without_removed = true;
    query.limit = 1;
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kept],
        "the filter stands before the limit"
    );
    // The vector part carries it too, before the cap: both items have a vector
    // and the query is vector-only; the removed item is the closer match, so a
    // cap of one holds it unless the filter stands first.
    s.set_embedding(kept, "m1", "Gone note\n", &[0.9, 0.1])
        .await
        .unwrap();
    s.set_embedding(removed, "m1", "Gone note removed\n", &[1.0, 0.0])
        .await
        .unwrap();
    let query = SearchQuery {
        text: "nothing matches this".into(),
        embedding: Some(vec![1.0, 0.0]),
        include_closed: true,
        without_removed: true,
        limit: 1,
        ..Default::default()
    };
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![kept],
        "the vector part's filter stands before the cap"
    );
}

/// `normal_only` keeps the normal items only — the search of a session
/// with the switch off never matches a sensitive item, so it neither lists nor
/// counts one.
pub async fn search_normal_only_skips_sensitive(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Secret pump note");
    draft.sensitivity = Sensitivity::Sensitive;
    let secret = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        "2026-12-08T11:00:00Z",
    )
    .await
    .created(0)
    .unwrap();
    let plain = create_one(
        s,
        ItemKind::Note,
        "Public pump note",
        "2026-12-08T10:00:00Z",
    )
    .await;
    assert_eq!(
        ids(s.search_items(&q("pump")).await.unwrap()).len(),
        2,
        "the default matches the sensitive item too, like today"
    );
    let mut query = q("pump");
    query.normal_only = true;
    let hits = ids(s.search_items(&query).await.unwrap());
    assert_eq!(hits, vec![plain], "normal_only keeps the normal item only");
    assert!(!hits.contains(&secret), "the sensitive item is not counted");
    // Before the limit: the sensitive item is the newer match, so a cap of one
    // holds it unless the filter stands first.
    let mut query = q("pump");
    query.normal_only = true;
    query.limit = 1;
    assert_eq!(
        ids(s.search_items(&query).await.unwrap()),
        vec![plain],
        "the filter stands before the limit"
    );
}
