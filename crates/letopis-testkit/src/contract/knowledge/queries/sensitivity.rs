//! Contract: the `sensitivity` query filter — the read narrows by the stored
//! level itself, before the limit.

use super::one_at;
use crate::contract::{FullStore, T0, T1, T2, apply_ops};
use letopis_core::change::{ChangeOp, ItemDraft, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::ItemQuery;

/// The `sensitivity` filter narrows the read itself, before the limit: the newest
/// item is a normal one, so a filter applied only after the limit would let it in
/// and drop the sensitive ones behind it.
pub async fn list_items_sensitivity_filter_applies_before_the_limit(s: &impl FullStore) {
    let older_secret = sensitive_at(s, "older secret note", T0).await;
    let secret = sensitive_at(s, "secret note", T1).await;
    // The normal item is the newest: with the limit and no filter, it is the one
    // that comes back.
    one_at(s, ItemKind::Note, "plain note", &[], T2).await;

    let q = ItemQuery {
        sensitivity: Some(Sensitivity::Sensitive),
        include_closed: true,
        limit: 1,
        ..Default::default()
    };
    let ids: Vec<ItemId> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect();
    assert_eq!(
        ids,
        vec![secret],
        "the newest sensitive one, not the newest item"
    );
    assert!(
        !ids.contains(&older_secret),
        "the older sensitive one is past the limit"
    );

    let q = ItemQuery {
        sensitivity: Some(Sensitivity::Normal),
        include_closed: true,
        ..Default::default()
    };
    let titles: Vec<String> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title)
        .collect();
    assert_eq!(
        titles,
        ["plain note"],
        "the normal filter leaves the sensitive ones out"
    );

    let q = ItemQuery {
        include_closed: true,
        ..Default::default()
    };
    assert_eq!(
        s.list_items(&q).await.unwrap().len(),
        3,
        "without the filter all three come back"
    );
}

/// One sensitive note titled `title`, filed at `at`; its id.
async fn sensitive_at(s: &impl FullStore, title: &str, at: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        at,
    )
    .await
    .created(0)
    .expect("created")
}
