//! Contract: standing pages. The derived views the engine keeps: create, read,
//! one page per scope, the update with its before-image, the undo of a create and of an
//! update, the retraction hook (a block goes in code when the items behind it die), the
//! waiting-on item filter the money scope reads, and the page proposal kind end to end.
//! The retraction, filter and proposal tests live in [`later`], the redo tests in
//! [`redo`], re-exported here.

mod later;
pub use later::*;

mod redo;
pub use redo::*;

mod undo_fields;
pub use undo_fields::*;

mod read_level;
pub use read_level::*;

use super::{FullStore, T0};
use crate::fixtures::ts;
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, ItemDraft, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::{ItemKind, Sensitivity, Topic};
use letopis_core::pages::{BuiltIn, PageBlock, PageScope};

// This file's days run apart (create, update, a later undo), unlike the shared T0..T3.
const T1: &str = "2026-12-09T11:00:00Z";
const T2: &str = "2026-12-10T12:00:00Z";

/// A create-page op.
fn create(question: &str, scope: PageScope, built_in: Option<BuiltIn>) -> ChangeOp {
    ChangeOp::CreatePage {
        question: question.to_string(),
        scope,
        built_in,
        sensitivity: Sensitivity::Normal,
        reason: "the dream found a pattern".to_string(),
    }
}

/// Applies a one-op set.
async fn apply_one(s: &impl FullStore, op: ChangeOp, at: &str) -> AppliedRun {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(op);
    s.apply(set, ts(at)).await.unwrap()
}

/// An update-page op over `sections`.
fn update(id: PageId, sections: Vec<PageBlock>, archived: bool, at_note: bool) -> ChangeOp {
    ChangeOp::UpdatePage {
        id,
        question: None,
        sections: sections
            .into_iter()
            .map(|block| letopis_core::pages::PageSection {
                name: "Likes".to_string(),
                blocks: vec![block],
            })
            .collect(),
        sensitivity: Sensitivity::Normal,
        archived,
        refreshed_at: if at_note { Some(ts(T1)) } else { None },
        reason: "refreshed".to_string(),
    }
}

/// A block citing `ids`.
fn block(ids: Vec<ItemId>) -> PageBlock {
    PageBlock::new("likes black coffee", ids)
}

/// Creates a page and returns it.
async fn make_page(
    s: &impl FullStore,
    question: &str,
    scope: PageScope,
    at: &str,
) -> letopis_core::pages::KnowledgePage {
    apply_one(s, create(question, scope.clone(), None), at).await;
    s.page_by_scope(&scope).await.unwrap().expect("created")
}

/// The most recent `page` run of the store.
async fn last_page_run(s: &impl FullStore) -> letopis_core::ids::RunId {
    let runs = s.recent_runs(Some(RunKind::Page), 5).await.unwrap();
    runs.first().expect("a page run").run
}

/// A live item of a kind, for the tests above.
async fn create_item(s: &impl FullStore, title: &str, at: &str) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, title),
        reason: "said".to_string(),
    });
    let applied = s.apply(set, ts(at)).await.unwrap();
    applied.created(0).expect("created")
}

/// A live decision, for the retraction tests.
async fn create_decision(s: &impl FullStore, title: &str, at: &str) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Decision, title),
        reason: "said".to_string(),
    });
    let applied = s.apply(set, ts(at)).await.unwrap();
    applied.created(0).expect("created")
}

/// An intention waiting on a condition.
async fn create_waiting(s: &impl FullStore, title: &str, waiting_on: &str, at: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.waiting_on = Some(waiting_on.to_string());
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "said".to_string(),
    });
    let applied = s.apply(set, ts(at)).await.unwrap();
    applied.created(0).expect("created")
}

/// Create, read by id, read by scope and list round-trip; the built-in kind and the
/// scope come back as stored, the page starts empty at version 1.
pub async fn create_and_read_round_trip(s: &impl FullStore) {
    let person = ItemId::new();
    let scope = PageScope::Person { item: person };
    let applied = apply_one(
        s,
        ChangeOp::CreatePage {
            question: "Who is Mira to me?".to_string(),
            scope: scope.clone(),
            built_in: Some(BuiltIn::Person),
            sensitivity: Sensitivity::Sensitive,
            reason: "three items about her".to_string(),
        },
        T0,
    )
    .await;
    assert_eq!(applied.changes.len(), 1, "the create wrote one row");
    let page = s.page_by_scope(&scope).await.unwrap().expect("created");
    assert_eq!(page.question, "Who is Mira to me?");
    assert_eq!(page.built_in, Some(BuiltIn::Person));
    assert_eq!(page.scope, scope);
    assert_eq!(page.sensitivity, Sensitivity::Sensitive);
    assert!(page.sections.is_empty(), "a page starts empty");
    assert_eq!(page.version, 1);
    assert!(!page.archived);
    assert_eq!(page.refreshed_at, None);
    assert_eq!(page.created_at, ts(T0));
    // By id, and an unknown id is None.
    assert_eq!(s.page(page.id).await.unwrap().map(|p| p.id), Some(page.id));
    assert_eq!(s.page(PageId::new()).await.unwrap(), None);
    // The list holds it; the me page is its own.
    assert_eq!(s.list_pages(false).await.unwrap().len(), 1);
    apply_one(s, create("Who am I?", PageScope::Me, Some(BuiltIn::Me)), T0).await;
    let me = s
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("the me page");
    assert_eq!(me.built_in, Some(BuiltIn::Me));
    assert_eq!(s.list_pages(false).await.unwrap().len(), 2);
    // The run is a `page` run, logged like any other change.
    let runs = s.recent_runs(Some(RunKind::Page), 10).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].changes, 1);
}

/// One page per scope: a second create on a held scope is a Conflict, a different
/// scope is a different page; an invalid question writes nothing.
pub async fn one_page_per_scope(s: &impl FullStore) {
    let scope = PageScope::Topic {
        topic: Topic::parse("home-lab").unwrap(),
    };
    make_page(s, "What is going on with home-lab?", scope.clone(), T0).await;
    let err = s
        .apply(
            {
                let mut set = ChangeSet::new(RunKind::Page, None);
                set.ops.push(create("Again?", scope.clone(), None));
                set
            },
            ts(T0),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a second page on the scope is a Conflict: {err:?}"
    );
    // A different scope of the same kind is fine.
    let other = PageScope::Topic {
        topic: Topic::parse("trips").unwrap(),
    };
    make_page(s, "What about trips?", other, T0).await;
    assert_eq!(s.list_pages(false).await.unwrap().len(), 2);
    // An over-long question is refused by the validation, before any write.
    let err = s
        .apply(
            {
                let mut set = ChangeSet::new(RunKind::Page, None);
                set.ops.push(create(&"q".repeat(301), PageScope::Me, None));
                set
            },
            ts(T0),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");
    assert_eq!(
        s.list_pages(false).await.unwrap().len(),
        2,
        "the refused set wrote nothing"
    );
}

/// The update takes the new state and bumps the version; the change log holds the
/// before-image, so undo can put the page back whole.
pub async fn update_bumps_version_and_logs(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let cited = ItemId::new();
    let applied = apply_one(
        s,
        update(page.id, vec![block(vec![cited])], false, true),
        T1,
    )
    .await;
    let updated = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(updated.version, 2);
    assert_eq!(updated.sections.len(), 1);
    assert_eq!(updated.sections[0].blocks.len(), 1);
    assert_eq!(updated.sections[0].blocks[0].based_on, vec![cited]);
    assert_eq!(updated.refreshed_at, Some(ts(T1)));
    assert!(!updated.archived);
    // The run is a `page` run with one row, and the row's before-image is the page as
    // it was: empty sections, version 1.
    let rows = s.run_changes(applied.run).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].page, Some(page.id));
    assert_eq!(rows[0].item, None);
    let before: serde_json::Value = rows[0].before.clone().expect("the before-image");
    assert_eq!(before["version"], serde_json::json!(1));
    assert_eq!(before["sections"], serde_json::json!([]));
    // The archive flag and the question change too.
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: Some("What waits on money, and what does each cost?".to_string()),
        sections: updated.sections.clone(),
        sensitivity: Sensitivity::Normal,
        archived: true,
        refreshed_at: Some(ts(T2)),
        reason: "the scope went quiet".to_string(),
    });
    s.apply(set, ts(T2)).await.unwrap();
    let archived = s.page(page.id).await.unwrap().expect("the page");
    assert!(archived.archived);
    assert_eq!(
        archived.question,
        "What waits on money, and what does each cost?"
    );
    assert_eq!(archived.version, 3);
    assert_eq!(
        s.list_pages(false).await.unwrap().len(),
        0,
        "an archived page leaves the live list"
    );
    assert_eq!(s.list_pages(true).await.unwrap().len(), 1);
}

/// A page's sensitivity follows the items it cites: an `UpdatePage` over cited
/// `Sensitive` items leaves the page `Sensitive` — through a later refresh too — and
/// nothing in the update path lowers it.
pub async fn an_update_over_sensitive_items_stays_sensitive(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "Blood pressure");
    draft.sensitivity = Sensitivity::Sensitive;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft,
        reason: "said".to_string(),
    });
    let cited = s
        .apply(set, ts(T0))
        .await
        .unwrap()
        .created(0)
        .expect("created");
    let page = make_page(s, "How am I?", PageScope::Me, T0).await;
    let sensitive_update = |sections: Vec<PageBlock>| match update(page.id, sections, false, true) {
        ChangeOp::UpdatePage {
            id,
            question,
            sections,
            archived,
            refreshed_at,
            reason,
            ..
        } => ChangeOp::UpdatePage {
            id,
            question,
            sections,
            sensitivity: Sensitivity::Sensitive,
            archived,
            refreshed_at,
            reason,
        },
        other => other,
    };
    apply_one(s, sensitive_update(vec![block(vec![cited])]), T1).await;
    let updated = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(updated.sensitivity, Sensitivity::Sensitive);
    // A later refresh over the same cited item keeps it.
    apply_one(s, sensitive_update(vec![block(vec![cited])]), T2).await;
    let again = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(again.sensitivity, Sensitivity::Sensitive);
    assert_eq!(again.version, 3);
}

/// Undo of an update takes its touched keys back field-wise: sections and
/// refresh time; the version moves up (current + 1), never back — a version that went
/// back would pass version check wrongly.
pub async fn undo_of_update_restores_the_page(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let cited = ItemId::new();
    let applied = apply_one(
        s,
        update(page.id, vec![block(vec![cited])], false, true),
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    let restored = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(restored.version, 3, "the version moves up, never back");
    assert!(restored.sections.is_empty(), "the empty state comes back");
    assert_eq!(restored.refreshed_at, None);
    assert!(!restored.archived);
    // The undo is itself an undo run whose row carries the original op.
    let runs = s.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
    assert_eq!(runs.len(), 1);
}

/// The version check: a write that names the page and the version the caller read
/// lands when the page is still there at that version — one run, one row, the
/// before-image at the old version.
pub async fn apply_if_unchanged_writes_at_the_expected_version(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    assert_eq!(page.version, 1, "a new page starts at version 1");
    let runs_before = s.recent_runs(None, 10).await.unwrap().len();
    let cited = ItemId::new();
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops
        .push(update(page.id, vec![block(vec![cited])], false, true));
    let applied = s
        .apply_if_unchanged(set, &[(page.id, page.version)], ts(T1))
        .await
        .unwrap();
    let updated = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        updated.version, 2,
        "the write landed on the version the caller read"
    );
    assert_eq!(updated.sections[0].blocks[0].based_on, vec![cited]);
    assert_eq!(updated.refreshed_at, Some(ts(T1)));
    assert_eq!(
        s.recent_runs(None, 10).await.unwrap().len(),
        runs_before + 1,
        "the checked write is one run like any other"
    );
    let rows = s.run_changes(applied.run).await.unwrap();
    assert_eq!(rows.len(), 1);
    let before: serde_json::Value = rows[0].before.clone().expect("the before-image");
    assert_eq!(
        before["version"],
        serde_json::json!(1),
        "the page as it was"
    );
}

/// A page that moved under the caller, or that is gone, refuses the write: a
/// `Conflict` for the moved one, `NotFound` for the missing one, and nothing written
/// in either case — the other writer's state stays.
pub async fn apply_if_unchanged_refuses_a_moved_or_missing_page_and_writes_nothing(
    s: &impl FullStore,
) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A plain writer moves the page on first, so the version the caller read is stale.
    let cited = ItemId::new();
    apply_one(
        s,
        update(page.id, vec![block(vec![cited])], false, true),
        T1,
    )
    .await;
    let runs_before = s.recent_runs(None, 10).await.unwrap().len();

    let mut stale = ChangeSet::new(RunKind::Page, None);
    stale.ops.push(update(
        page.id,
        vec![block(vec![ItemId::new()])],
        true,
        false,
    ));
    let err = s
        .apply_if_unchanged(stale, &[(page.id, 1)], ts(T2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    let untouched = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(untouched.version, 2, "the moved page keeps its own version");
    assert_eq!(
        untouched.sections[0].blocks[0].based_on,
        vec![cited],
        "the writer that landed keeps its sections"
    );
    assert!(!untouched.archived, "the refused archive did not land");
    assert_eq!(
        s.recent_runs(None, 10).await.unwrap().len(),
        runs_before,
        "the refused set wrote no run"
    );

    // A page that is not there at all is a NotFound, and the set that would have
    // written an item on its own writes nothing either.
    let mut gone = ChangeSet::new(RunKind::Page, None);
    gone.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Note, "A note beside a page that is gone"),
        reason: "filed".to_string(),
    });
    let missing = PageId::new();
    let err = s
        .apply_if_unchanged(gone, &[(missing, 1)], ts(T2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)), "{err:?}");
    assert_eq!(
        s.recent_runs(None, 10).await.unwrap().len(),
        runs_before,
        "the refused set wrote no run"
    );
}

/// Undo of a create deletes the page — the faithful reversal — and undoing the undo
/// brings it back from the undo row's before-image.
pub async fn undo_of_create_deletes_the_page(s: &impl FullStore) {
    let scope = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    let page = make_page(s, "What is waiting on money?", scope, T0).await;
    // The create is the page's own run: undo it.
    let run = last_page_run(s).await;
    s.undo(UndoTarget::Run(run), ts(T1)).await.unwrap();
    assert_eq!(s.page(page.id).await.unwrap(), None, "the page is gone");
    // Undoing the undo restores it whole, from the undo row's before-image.
    let undo_runs = s.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
    assert_eq!(undo_runs.len(), 1);
    s.undo(UndoTarget::Run(undo_runs[0].run), ts(T2))
        .await
        .unwrap();
    let back = s.page(page.id).await.unwrap().expect("restored");
    assert_eq!(back.question, "What is waiting on money?");
    assert_eq!(back.version, 1);
    assert!(!back.archived);
}
