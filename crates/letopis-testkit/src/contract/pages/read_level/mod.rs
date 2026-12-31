//! Contract: the level of a page when it is read — the strictest of the
//! stored level, the scope's person or project and the items its sections cite. A
//! raise and a lowering both show at once, an old row is right without a refresh, and
//! the writes and the undo keep the stored level. Registered under the `pages` group
//! (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2, apply_one, make_page};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::{ItemKind, Sensitivity, Topic};
use letopis_core::pages::{KnowledgePage, PageBlock, PageScope, PageSection};

mod removed;
pub use removed::*;

/// A fourth time, for the redo: this file's days run apart (the shared T0..T3 are
/// one hour apart on 2026-12-08).
const T4: &str = "2026-12-11T13:00:00Z";

/// The page's sections, one per block: every block in its own section.
fn one_block_sections(ids: &[ItemId]) -> Vec<PageSection> {
    ids.iter()
        .map(|id| PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![*id])],
        })
        .collect()
}

/// An item at `level` of `kind`, titled `title`; its id.
async fn item_at(
    s: &impl FullStore,
    kind: ItemKind,
    title: &str,
    level: Sensitivity,
    at: &str,
) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.sensitivity = level;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "said".to_string(),
    });
    s.apply(set, ts(at))
        .await
        .unwrap()
        .created(0)
        .expect("created")
}

/// A Person item at `level`, titled `title`; its id.
async fn person(s: &impl FullStore, title: &str, level: Sensitivity, at: &str) -> ItemId {
    item_at(s, ItemKind::Person, title, level, at).await
}

/// The item's level set to `level` at `at`.
async fn set_level(s: &impl FullStore, id: ItemId, level: Sensitivity, at: &str) {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Update {
        id,
        patch: ItemPatch {
            sensitivity: Some(level),
            ..ItemPatch::default()
        },
        reason: "the owner decided".to_string(),
    });
    s.apply(set, ts(at)).await.unwrap();
}

/// A page on `scope`, stored at `level` and filled with `sections`, at `at`; the page.
async fn page_at(
    s: &impl FullStore,
    question: &str,
    scope: PageScope,
    level: Sensitivity,
    sections: Vec<PageSection>,
    at: &str,
) -> KnowledgePage {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope: scope.clone(),
        built_in: None,
        sensitivity: level,
        reason: "the dream found a pattern".to_string(),
    });
    s.apply(set, ts(at)).await.unwrap();
    let page = s.page_by_scope(&scope).await.unwrap().expect("the page");
    if !sections.is_empty() {
        apply_one(
            s,
            ChangeOp::UpdatePage {
                id: page.id,
                question: None,
                sections: sections.clone(),
                sensitivity: level,
                archived: false,
                refreshed_at: Some(ts(at)),
                reason: "refreshed".to_string(),
            },
            at,
        )
        .await;
    }
    s.page(page.id).await.unwrap().expect("the page")
}

/// The page's level as the read gives it, by id.
async fn level_of(s: &impl FullStore, id: PageId) -> Sensitivity {
    s.page(id).await.unwrap().expect("the page").sensitivity
}

/// A Normal page about a Sensitive person reads Sensitive: the question holds the
/// person's name, and the page is at least as strict as what it is about.
pub async fn a_normal_page_about_a_sensitive_person_reads_sensitive(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Sensitive, T0).await;
    let scope = PageScope::Person { item: mira };
    let page = make_page(s, "Who is Mira to me?", scope.clone(), T0).await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the person is sensitive"
    );
    assert_eq!(
        s.page_by_scope(&scope)
            .await
            .unwrap()
            .expect("the page")
            .sensitivity,
        Sensitivity::Sensitive,
        "the scope read raises it too"
    );
}

/// A Normal page about a Sensitive project reads Sensitive.
pub async fn a_normal_page_about_a_sensitive_project_reads_sensitive(s: &impl FullStore) {
    let project = item_at(s, ItemKind::Project, "Home lab", Sensitivity::Sensitive, T0).await;
    let page = page_at(
        s,
        "What is going on with the home lab?",
        PageScope::Project { item: project },
        Sensitivity::Normal,
        Vec::new(),
        T0,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the project is sensitive"
    );
}

/// A page citing one Sensitive item in its second section reads Sensitive: the
/// level follows the citations, not only the first block.
pub async fn a_page_citing_a_sensitive_item_in_its_second_section_reads_sensitive(
    s: &impl FullStore,
) {
    let plain = item_at(s, ItemKind::Note, "Black coffee", Sensitivity::Normal, T0).await;
    let secret = item_at(
        s,
        ItemKind::Note,
        "Blood pressure",
        Sensitivity::Sensitive,
        T0,
    )
    .await;
    let page = page_at(
        s,
        "How am I?",
        PageScope::Me,
        Sensitivity::Normal,
        one_block_sections(&[plain, secret]),
        T1,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the second section cites a sensitive item"
    );
}

/// An item raised after the page was written and lowered again leaves the page
/// Normal again: the read follows both, and nothing is stored.
pub async fn an_item_raised_then_lowered_leaves_the_page_normal_again(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Normal, T0).await;
    let page = make_page(
        s,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        T0,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Normal,
        "the page starts Normal"
    );
    set_level(s, mira, Sensitivity::Sensitive, T1).await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the raise shows at once"
    );
    set_level(s, mira, Sensitivity::Normal, T2).await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Normal,
        "the lowering shows at once"
    );
    assert_eq!(
        s.item(mira).await.unwrap().expect("the person").sensitivity,
        Sensitivity::Normal,
        "the item's own level"
    );
}

/// A stored Sensitive page stays Sensitive: the read only ever raises, and a page
/// whose scope and citations are Normal keeps its own stored level.
pub async fn a_stored_sensitive_page_stays_sensitive(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Normal, T0).await;
    let plain = item_at(s, ItemKind::Note, "Black coffee", Sensitivity::Normal, T0).await;
    let page = page_at(
        s,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        Sensitivity::Sensitive,
        one_block_sections(&[plain]),
        T1,
    )
    .await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the stored level stays"
    );
    assert_eq!(
        s.list_pages(false)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == page.id)
            .expect("the page in the list")
            .sensitivity,
        Sensitivity::Sensitive,
        "the list keeps it too"
    );
}

/// The list keeps each page's own level and the store's order: the person page,
/// the citation page and a plain page, newest first.
pub async fn the_list_keeps_each_pages_own_level_and_its_order(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Sensitive, T0).await;
    let secret = item_at(
        s,
        ItemKind::Note,
        "Blood pressure",
        Sensitivity::Sensitive,
        T0,
    )
    .await;
    let plain = item_at(s, ItemKind::Note, "Black coffee", Sensitivity::Normal, T0).await;
    let person_page = make_page(s, "Who is Mira?", PageScope::Person { item: mira }, T0).await;
    let cited_page = page_at(
        s,
        "How am I?",
        PageScope::Me,
        Sensitivity::Normal,
        one_block_sections(&[secret]),
        T1,
    )
    .await;
    let plain_page = page_at(
        s,
        "What is going on?",
        PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap(),
        },
        Sensitivity::Normal,
        one_block_sections(&[plain]),
        T2,
    )
    .await;
    let list = s.list_pages(false).await.unwrap();
    assert_eq!(
        list.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![plain_page.id, cited_page.id, person_page.id],
        "newest update first"
    );
    let levels: Vec<Sensitivity> = list.iter().map(|p| p.sensitivity).collect();
    assert_eq!(
        levels,
        vec![
            Sensitivity::Normal,
            Sensitivity::Sensitive,
            Sensitivity::Sensitive
        ],
        "each page takes its own"
    );
}

/// Every read method returns the worked-out level: the page by id, the page by
/// scope and the list all say Sensitive for one page about a Sensitive person.
pub async fn every_read_method_returns_the_worked_out_level(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Sensitive, T0).await;
    let scope = PageScope::Person { item: mira };
    let page = make_page(s, "Who is Mira to me?", scope.clone(), T0).await;
    assert_eq!(level_of(s, page.id).await, Sensitivity::Sensitive);
    assert_eq!(
        s.page_by_scope(&scope)
            .await
            .unwrap()
            .expect("the page")
            .sensitivity,
        Sensitivity::Sensitive
    );
    assert_eq!(
        s.list_pages(false)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == page.id)
            .expect("the page in the list")
            .sensitivity,
        Sensitivity::Sensitive
    );
    assert_eq!(
        s.list_pages(true)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == page.id)
            .expect("the page in the archived list")
            .sensitivity,
        Sensitivity::Sensitive
    );
}

/// Undo and redo keep the stored level: the page is Normal, the person is raised,
/// the page changes and is undone — the stored level is Normal and the read says
/// Sensitive; lowering the person and redoing leaves the page Normal.
pub async fn undo_and_redo_of_a_page_change_keep_the_stored_level(s: &impl FullStore) {
    let mira = person(s, "Mira", Sensitivity::Normal, T0).await;
    let cited = item_at(s, ItemKind::Note, "Black coffee", Sensitivity::Normal, T0).await;
    let page = make_page(
        s,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        T0,
    )
    .await;
    set_level(s, mira, Sensitivity::Sensitive, T1).await;
    let run = apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: one_block_sections(&[cited]),
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(ts(T1)),
            reason: "refreshed".to_string(),
        },
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Sensitive,
        "the read still says Sensitive: the person is raised"
    );
    set_level(s, mira, Sensitivity::Normal, T2).await;
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Normal,
        "the undo stored Normal, not the raised level"
    );
    let undo_run = s
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    s.undo(UndoTarget::Run(undo_run), ts(T4)).await.unwrap();
    assert_eq!(
        level_of(s, page.id).await,
        Sensitivity::Normal,
        "the redo stores the stored level too"
    );
    assert_eq!(
        s.page(page.id)
            .await
            .unwrap()
            .expect("the page")
            .sections
            .len(),
        1,
        "the change is back"
    );
}
