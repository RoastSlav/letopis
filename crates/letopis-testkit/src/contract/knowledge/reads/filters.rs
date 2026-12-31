//! The OR person filter.

use super::super::super::{FullStore, T0, apply_ops};
use super::super::one;
use letopis_core::change::{ChangeOp, ItemDraft, ItemRef, RunKind};
use letopis_core::item::ItemKind;
use letopis_core::ports::ItemQuery;

/// The OR person filter: one query returns the items for
/// any of the listed people — the person pages read them in one go; the single
/// `person` filter and an empty list keep their meanings.
pub async fn persons_filter_is_an_or(s: &impl FullStore) {
    let mira = one(s, ItemKind::Person, "Mira", &[]).await;
    let ivan = one(s, ItemKind::Person, "Ivan", &[]).await;
    let georgi = one(s, ItemKind::Person, "Georgi", &[]).await;
    // Two notes about Mira, one about Ivan, one about Georgi, one about no one.
    for (title, person) in [
        ("coffee", Some(mira)),
        ("tea", Some(mira)),
        ("bike", Some(ivan)),
        ("trip", Some(georgi)),
        ("milk", None),
    ] {
        let mut draft = ItemDraft::new(ItemKind::Note, title);
        draft.person = person.map(ItemRef::Existing);
        apply_ops(
            s,
            RunKind::Filing,
            vec![ChangeOp::Create {
                draft,
                reason: "test".into(),
            }],
            T0,
        )
        .await;
    }

    let q = ItemQuery {
        persons: vec![mira, ivan],
        ..Default::default()
    };
    let mut titles: Vec<String> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title)
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        vec!["bike".to_string(), "coffee".to_string(), "tea".to_string()],
        "the items for any of the two people"
    );
    // The single `person` filter still narrows to one.
    let q = ItemQuery {
        person: Some(ivan),
        ..Default::default()
    };
    let titles: Vec<String> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title)
        .collect();
    assert_eq!(titles, vec!["bike".to_string()]);
    // An empty list is no filter of its own: every note comes back.
    let q = ItemQuery {
        kinds: vec![ItemKind::Note],
        persons: vec![],
        ..Default::default()
    };
    assert_eq!(s.list_items(&q).await.unwrap().len(), 5);
}
