//! Structure-op apply tests: Remove (hidden from default lists), MergeTopics (renamed
//! everywhere) and Link (readable from both ends).

use super::super::one;
use crate::contract::{FullStore, T1, T2, apply_ops};
use crate::fixtures::{create, topic, ts};
use letopis_core::change::{ChangeOp, ItemRef, Relation, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus};
use letopis_core::ports::{ItemQuery, LinkInfo};

/// Removing marks the item removed; default lists hide it, `include_closed` shows it.
pub async fn remove_hides_from_default_lists(s: &impl FullStore) {
    let keep = one(s, ItemKind::Note, "LG NeatStack specs", &["home-lab"]).await;
    let gone = one(
        s,
        ItemKind::Note,
        "LG NeatStack specs (again)",
        &["home-lab"],
    )
    .await;
    let op = ChangeOp::Remove {
        id: gone,
        reason: "duplicate".into(),
    };
    apply_ops(s, RunKind::Check, vec![op], T1).await;
    assert_eq!(
        s.item(gone).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    let live = s.list_items(&ItemQuery::default()).await.unwrap();
    assert_eq!(live.iter().map(|i| i.id).collect::<Vec<_>>(), vec![keep]);
    let all = s
        .list_items(&ItemQuery {
            include_closed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

/// Merging topics renames them on every item without duplicates.
pub async fn merge_topics_renames_everywhere(s: &impl FullStore) {
    let a = one(s, ItemKind::Intention, "Bigger sofa", &["apartments"]).await;
    let b = one(
        s,
        ItemKind::Intention,
        "Green lamp",
        &["apartments", "real-estate"],
    )
    .await;
    let c = one(s, ItemKind::Note, "Vidin museum", &["travel"]).await;
    let op = ChangeOp::MergeTopics {
        from: vec![topic("apartments")],
        into: topic("real-estate"),
        reason: "same thing".into(),
    };
    let run = apply_ops(s, RunKind::Tidy, vec![op], T1).await;
    assert_eq!(
        s.item(a).await.unwrap().unwrap().topics,
        vec![topic("real-estate")]
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().topics,
        vec![topic("real-estate")]
    );
    assert_eq!(
        s.item(c).await.unwrap().unwrap().topics,
        vec![topic("travel")]
    );
    // Undo brings the old topics back.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(a).await.unwrap().unwrap().topics,
        vec![topic("apartments")]
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().topics,
        vec![topic("apartments"), topic("real-estate")]
    );
}

/// Links can be read from both ends.
pub async fn links_both_directions(s: &impl FullStore) {
    let maria = one(s, ItemKind::Person, "Maria", &[]).await;
    let ops = vec![
        create(ItemKind::Intention, "Matcha set for Maria", &["gifts"]),
        ChangeOp::Link {
            from: ItemRef::New(0),
            to: ItemRef::Existing(maria),
            relation: Relation::For,
            reason: "gift idea".into(),
        },
    ];
    let run = apply_ops(s, RunKind::Filing, ops, T1).await;
    let gift = run.created(0).unwrap();
    let expected = LinkInfo {
        relation: Relation::For,
        from: gift,
        to: maria,
    };
    assert_eq!(s.links(gift).await.unwrap(), vec![expected]);
    assert_eq!(s.links(maria).await.unwrap(), vec![expected]);
}
