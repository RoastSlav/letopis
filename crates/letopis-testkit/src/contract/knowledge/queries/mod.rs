//! Contract: item queries and topic counts.
//! The shared helpers (`one`, `update`) live in `super`; `apply_ops` and
//! the time constants live in the contract root.

use super::super::{FullStore, T0, T1, T2, apply_ops};
use super::{one, update};
use crate::fixtures::{create, topic, ts};
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, ItemRef, RunKind};
use letopis_core::ids::ItemId;

use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::ItemQuery;

/// List filters combine; results are newest update first; dormant and closed rules apply.
pub async fn queries_filter_and_order(s: &impl FullStore) {
    let car = one(s, ItemKind::Project, "The car", &["car"]).await;
    let mut old = ItemDraft::new(ItemKind::Task, "Replace front wipers");
    old.project = Some(ItemRef::Existing(car));
    old.topics = vec![topic("car")];
    old.dormant = true;
    apply_ops(
        s,
        RunKind::Import,
        vec![ChangeOp::Create {
            draft: old,
            reason: "import".into(),
        }],
        T0,
    )
    .await;
    let mut fresh = ItemDraft::new(ItemKind::Task, "Fix the welder pump");
    fresh.project = Some(ItemRef::Existing(car));
    fresh.topics = vec![topic("car")];
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft: fresh,
            reason: "said".into(),
        }],
        T1,
    )
    .await;
    let fresh = run.created(0).unwrap();
    one(s, ItemKind::Task, "Try Cirrus1-HD", &["ai"]).await;

    let q = ItemQuery {
        kinds: vec![ItemKind::Task],
        project: Some(car),
        ..Default::default()
    };
    let titles: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.title)
        .collect();
    assert_eq!(
        titles,
        ["Fix the welder pump", "Replace front wipers"],
        "newest update first"
    );

    let q = ItemQuery {
        topic: Some(topic("car")),
        awake_only: true,
        ..Default::default()
    };
    let ids: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert!(ids.contains(&fresh) && !ids.iter().any(|i| *i != fresh && *i != car));

    let q = ItemQuery {
        updated_since: Some(ts(T1)),
        ..Default::default()
    };
    assert_eq!(s.list_items(&q).await.unwrap().len(), 1);

    let q = ItemQuery {
        kinds: vec![ItemKind::Task],
        limit: 1,
        ..Default::default()
    };
    assert_eq!(s.list_items(&q).await.unwrap().len(), 1);

    let done = ItemPatch {
        status: Some(ItemStatus::Done),
        ..Default::default()
    };
    apply_ops(s, RunKind::User, vec![update(fresh, done)], T2).await;
    let q = ItemQuery {
        kinds: vec![ItemKind::Task],
        project: Some(car),
        ..Default::default()
    };
    assert_eq!(
        s.list_items(&q).await.unwrap().len(),
        1,
        "done tasks are closed"
    );
}

/// The `topics` query filter is an OR across the listed topics: an item matches when it
/// carries any of them, and one query returns them together.
pub async fn topics_filter_is_an_or(s: &impl FullStore) {
    let car = one(s, ItemKind::Note, "a", &["car"]).await;
    let ai = one(s, ItemKind::Note, "b", &["ai"]).await;
    let travel = one(s, ItemKind::Note, "c", &["travel"]).await;
    let both = one(s, ItemKind::Note, "d", &["car", "travel"]).await;
    let q = ItemQuery {
        topics: vec![topic("car"), topic("ai")],
        ..Default::default()
    };
    let mut ids: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    ids.sort();
    let mut want = vec![car, ai, both];
    want.sort();
    assert_eq!(ids, want, "only the items with one of the topics");
    let q = ItemQuery {
        topics: vec![topic("car"), topic("travel")],
        ..Default::default()
    };
    let mut ids: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    ids.sort();
    let mut want = vec![car, travel, both];
    want.sort();
    assert_eq!(ids, want, "d carries both, it matches once");
}

/// `stale_or_dormant_before` keeps only the items a nudge could take:
/// dormant ones whatever their age, stale ones whatever their flag, fresh awake ones out.
pub async fn stale_or_dormant_filter(s: &impl FullStore) {
    let fresh = one_at(s, ItemKind::Note, "Fresh note", &["car"], T2).await;
    let mut dormant_draft = ItemDraft::new(ItemKind::Note, "Dormant note");
    dormant_draft.dormant = true;
    dormant_draft.topics = vec![topic("car")];
    let dormant = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft: dormant_draft,
            reason: "test".into(),
        }],
        T2,
    )
    .await
    .created(0)
    .expect("created");
    let old = one_at(
        s,
        ItemKind::Note,
        "Old note",
        &["car"],
        "2026-01-01T00:00:00Z",
    )
    .await;

    let q = ItemQuery {
        topics: vec![topic("car")],
        stale_or_dormant_before: Some(ts(T1)),
        ..Default::default()
    };
    let mut ids: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    ids.sort();
    let mut want = vec![dormant, old];
    want.sort();
    assert_eq!(
        ids, want,
        "the fresh awake item is out, the dormant and the old are in"
    );

    let q = ItemQuery {
        topics: vec![topic("car")],
        ..Default::default()
    };
    let mut all: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    all.sort();
    let mut want = vec![fresh, dormant, old];
    want.sort();
    assert_eq!(
        all, want,
        "without the filter every item on the topic comes back"
    );

    // updated_before bounds the upper side: with more than the limit's worth of
    // items changed after the window, the window's own items still come back.
    one_at(s, ItemKind::Note, "in window", &[], "2026-03-10T10:00:00Z").await;
    for day in 1..=5 {
        one_at(
            s,
            ItemKind::Note,
            &format!("after {day}"),
            &[],
            &format!("2026-04-{day:02}T10:00:00Z"),
        )
        .await;
    }
    let q = ItemQuery {
        updated_since: Some(ts("2026-03-01T00:00:00Z")),
        updated_before: Some(ts("2026-04-01T00:00:00Z")),
        limit: 2,
        ..Default::default()
    };
    let titles: Vec<_> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.title)
        .collect();
    assert_eq!(titles, vec!["in window"]);
}

/// One item with topics, created at `at` (the default `one` helper always uses T0).
pub(crate) async fn one_at(
    s: &impl FullStore,
    kind: ItemKind,
    title: &str,
    topics: &[&str],
    at: &str,
) -> ItemId {
    apply_ops(s, RunKind::Filing, vec![create(kind, title, topics)], at)
        .await
        .created(0)
        .expect("created")
}

/// Topic counts include live items only, most used first, then by name.
pub async fn topics_count_live_items(s: &impl FullStore) {
    one(s, ItemKind::Note, "a", &["car", "travel"]).await;
    one(s, ItemKind::Note, "b", &["car"]).await;
    let gone = one(s, ItemKind::Note, "c", &["travel", "ai"]).await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: gone,
            reason: "x".into(),
        }],
        T1,
    )
    .await;
    let t = s.topics().await.unwrap();
    assert_eq!(t, vec![(topic("car"), 2), (topic("travel"), 1)]);
}

mod paging;
mod removed;
mod sensitivity;

pub use paging::*;
pub use removed::*;
pub use sensitivity::*;

/// A `Create` op for a sensitive note with `title` and `topics`.
fn sensitive_create(title: &str, topics: &[&str]) -> ChangeOp {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    draft.topics = topics.iter().map(|t| topic(t)).collect();
    ChangeOp::Create {
        draft,
        reason: "test".into(),
    }
}

/// `topics_visible(false)` leaves out a topic only sensitive items carry.
pub async fn topics_visible_hides_topics_only_sensitive_items_carry(s: &impl FullStore) {
    one(s, ItemKind::Note, "a", &["car"]).await;
    apply_ops(
        s,
        RunKind::Filing,
        vec![sensitive_create("secret", &["secret-topic"])],
        T1,
    )
    .await;
    assert_eq!(
        s.topics_visible(false).await.unwrap(),
        vec![(topic("car"), 1)],
        "the sensitive-only topic is absent"
    );
    assert_eq!(
        s.topics_visible(true).await.unwrap(),
        vec![(topic("car"), 1), (topic("secret-topic"), 1)],
        "with the flag on both topics come back"
    );
}

/// `topics_visible(false)` counts only normal items for a topic they share.
pub async fn topics_visible_counts_only_normal_items_for_a_shared_topic(s: &impl FullStore) {
    one(s, ItemKind::Note, "a", &["shared"]).await;
    one(s, ItemKind::Note, "b", &["shared"]).await;
    apply_ops(
        s,
        RunKind::Filing,
        vec![sensitive_create("secret", &["shared"])],
        T1,
    )
    .await;
    assert_eq!(
        s.topics_visible(false).await.unwrap(),
        vec![(topic("shared"), 2)],
        "the sensitive item does not count"
    );
    assert_eq!(
        s.topics_visible(true).await.unwrap(),
        vec![(topic("shared"), 3)],
        "with the flag on all three count"
    );
}

/// `topics_visible(true)` is the same as `topics()`.
pub async fn topics_visible_with_sensitive_included_equals_topics(s: &impl FullStore) {
    one(s, ItemKind::Note, "a", &["car", "travel"]).await;
    apply_ops(
        s,
        RunKind::Filing,
        vec![sensitive_create("secret", &["car", "ai"])],
        T1,
    )
    .await;
    let gone = one(s, ItemKind::Note, "c", &["ai"]).await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: gone,
            reason: "x".into(),
        }],
        T2,
    )
    .await;
    assert_eq!(
        s.topics_visible(true).await.unwrap(),
        s.topics().await.unwrap(),
        "true is the same as topics()"
    );
}

/// `count_live_items` equals the length of the default `list_items` over a mixed set:
/// the live and the dormant items count, the done and the removed ones do not. Only
/// the four items it saved can give the expected value — nothing else is in the store.
pub async fn count_live_items_matches_the_default_list(s: &impl FullStore) {
    // Live: counts.
    one(s, ItemKind::Task, "live task", &[]).await;
    // Dormant but live: counts, like the default list keeps it.
    let mut dormant = ItemDraft::new(ItemKind::Task, "dormant task");
    dormant.dormant = true;
    apply_ops(
        s,
        RunKind::Import,
        vec![ChangeOp::Create {
            draft: dormant,
            reason: "import".into(),
        }],
        T0,
    )
    .await;
    // Done: closed, out.
    let done = one(s, ItemKind::Task, "done task", &[]).await;
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            done,
            ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    // Removed: out.
    let gone = one(s, ItemKind::Task, "gone task", &[]).await;
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Remove {
            id: gone,
            reason: "x".into(),
        }],
        T2,
    )
    .await;
    assert_eq!(
        s.count_live_items().await.unwrap(),
        2,
        "the live and the dormant ones"
    );
    assert_eq!(
        s.count_live_items().await.unwrap(),
        s.list_items(&ItemQuery::default()).await.unwrap().len() as u32,
        "the count equals the default list it replaced"
    );
}
