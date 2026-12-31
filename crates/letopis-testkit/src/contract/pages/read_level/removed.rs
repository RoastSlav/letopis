//! Contract: the ids a page names that are no longer there: a removed
//! item still counts — its name may still be in the question — and only an id the
//! store has no row for counts as nothing. Registered under the `pages` group through
//! [`super`].

use super::{
    FullStore, T0, T1, T2, item_at, level_of, make_page, one_block_sections, page_at, person,
};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope, PageSection};

/// A removed cited item still counts: the block citing it
/// beside a live one keeps its text, so the page keeps the item's level.
pub async fn a_removed_cited_item_still_counts(s: &impl FullStore) {
    let secret = item_at(
        s,
        ItemKind::Note,
        "Blood pressure",
        Sensitivity::Sensitive,
        T0,
    )
    .await;
    // One block citing both: the retraction only flags it (the plain citation is
    // live), so the removed item's citation stays in the page.
    let plain = item_at(s, ItemKind::Note, "Black coffee", Sensitivity::Normal, T0).await;
    let page = page_at(
        s,
        "How am I?",
        PageScope::Me,
        Sensitivity::Normal,
        vec![PageSection {
            name: "Notes".to_string(),
            blocks: vec![PageBlock::new("how am I", vec![secret, plain])],
        }],
        T1,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the citation raises it while it is there"
    );
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Remove {
        id: secret,
        reason: "gone".to_string(),
    });
    s.apply(set, ts(T2)).await.unwrap();
    assert_eq!(
        s.item(secret).await.unwrap().expect("the item").status,
        ItemStatus::Removed,
        "the item is removed"
    );
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "a removed item still counts"
    );
}

/// A removed person still raises the page about them: their name is still in the
/// question, so the page keeps their level.
pub async fn a_removed_person_still_raises_the_page_about_them(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Sensitive, T0).await;
    let page = make_page(
        s,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        T0,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the person raises it while they are there"
    );
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::Remove {
        id: mira,
        reason: "gone".to_string(),
    });
    s.apply(set, ts(T1)).await.unwrap();
    assert_eq!(
        s.item(mira).await.unwrap().expect("the person").status,
        ItemStatus::Removed,
        "the person is removed"
    );
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "a removed person still counts"
    );
}

/// An id with no row counts as nothing: the page takes its stored level alone —
/// Normal stays Normal and Sensitive stays Sensitive, in its scope and in its
/// citations.
pub async fn an_id_with_no_row_takes_the_stored_level(s: &impl FullStore) {
    let missing = ItemId::new();
    let normal = page_at(
        s,
        "How am I?",
        PageScope::Me,
        Sensitivity::Normal,
        one_block_sections(&[missing]),
        T1,
    )
    .await;
    assert_eq!(
        level_of(s, normal.id).await,
        Sensitivity::Normal,
        "a cited id with no row raises nothing"
    );
    let sensitive = page_at(
        s,
        "Who is Mira to me?",
        PageScope::Person { item: missing },
        Sensitivity::Sensitive,
        Vec::new(),
        T1,
    )
    .await;
    assert_eq!(
        level_of(s, sensitive.id).await,
        Sensitivity::Sensitive,
        "a scope id with no row lowers nothing"
    );
}
