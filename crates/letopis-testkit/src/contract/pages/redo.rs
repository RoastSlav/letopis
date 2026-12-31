//! Contract: undoing an undo of page and owner rows: a re-applied page row
//! refuses when the world changed since, a retraction row keeps the page a night refresh
//! rewrote, and the user marker refuses when it was set since. Registered under the
//! `pages` group (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2, apply_one, create, create_item, make_page, update};
use crate::fixtures::ts;
use letopis_core::change::{
    AppliedRun, ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, PageId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Topic};
use letopis_core::pages::{ME_OWNER_KEY, PageBlock, PageScope};

/// The newest undo run.
async fn newest_undo_run(s: &impl FullStore) -> RunId {
    s.recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run
}

/// An update of page `id` citing `ids` in one block.
fn cite(id: PageId, ids: Vec<ItemId>) -> ChangeOp {
    update(
        id,
        vec![PageBlock::new("likes black coffee", ids)],
        false,
        true,
    )
}

/// A live Person item, for the user marker tests.
async fn create_person(s: &impl FullStore, title: &str, at: &str) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Person, title),
        reason: "said".to_string(),
    });
    s.apply(set, ts(at))
        .await
        .unwrap()
        .created(0)
        .expect("created")
}

/// One item update op.
fn item_update(id: ItemId, body: &str) -> ChangeOp {
    ChangeOp::Update {
        id,
        patch: ItemPatch {
            body: Some(body.to_string()),
            ..ItemPatch::default()
        },
        reason: "noted".to_string(),
    }
}

/// A create's scope taken since refuses: the run's item row is re-applied first
/// and the create refuses on the newer page holding the scope — the whole undo is rolled
/// back with it.
pub async fn redo_refuses_a_page_scope_taken_since(s: &impl FullStore) {
    let item = create_item(s, "Buy a telescope", T0).await;
    // Run 1: an update of the item, then a create on a fresh scope — the create is
    // the second row the redo handles.
    let scope = PageScope::Topic {
        topic: Topic::parse("home-lab").unwrap(),
    };
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(item_update(item, "the telescope waits"));
    set.ops.push(create(
        "What is going on with home-lab?",
        scope.clone(),
        None,
    ));
    let run: AppliedRun = s.apply(set, ts(T1)).await.unwrap();
    // Undo: the create's page goes, the update comes off.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let item_undone = s.item(item).await.unwrap().unwrap();
    assert_eq!(item_undone.body, "", "the update came off");
    // The scope is taken since: a new page on it.
    make_page(s, "What about home-lab now?", scope, T2).await;
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo the undo run: the item row is re-applied first, the create row refuses —
    // the whole undo is rolled back with it.
    let err = s
        .undo(
            UndoTarget::Run(newest_undo_run(s).await),
            ts("2026-12-11T13:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    let item_now = s.item(item).await.unwrap().unwrap();
    assert_eq!(item_now.body, item_undone.body, "the update rolled back");
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// A page changed since refuses: the run updates two pages, the undo comes
/// off, a later run rewrites page B's sections — the redo re-applies page A's row
/// first (the order rule runs a re-applied run oldest first) and refuses on page B,
/// rolling the whole undo back with it.
pub async fn redo_refuses_a_page_changed_since(s: &impl FullStore) {
    let a = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let b = make_page(
        s,
        "What is going on with home-lab?",
        PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap(),
        },
        T0,
    )
    .await;
    let cited = ItemId::new();
    // Run 1: an update of each page.
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(cite(a.id, vec![cited]));
    set.ops.push(cite(b.id, vec![cited]));
    let run = s.apply(set, ts(T1)).await.unwrap();
    // Undo: both updates come off.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let b_undone = s.page(b.id).await.unwrap().expect("the page");
    // Page B is changed since: a later update rewrites its sections.
    apply_one(s, cite(b.id, vec![cited, cited]), T2).await;
    let b_kept = s.page(b.id).await.unwrap().expect("the page");
    assert_ne!(
        b_kept.sections, b_undone.sections,
        "the later change rewrote them"
    );
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo the undo run: page A's row is re-applied first, page B's refuses —
    // the whole undo is rolled back with it.
    let err = s
        .undo(
            UndoTarget::Run(newest_undo_run(s).await),
            ts("2026-12-11T13:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    let a_now = s.page(a.id).await.unwrap().expect("the page");
    assert!(a_now.sections.is_empty(), "page A's re-apply rolled back");
    let b_now = s.page(b.id).await.unwrap().expect("the page");
    assert_eq!(
        b_now.sections, b_kept.sections,
        "page B keeps the newer sections"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// Two updates of one page replay oldest first: both stores run a
/// re-applied run ascending, so the newer state of the page stands and no row is
/// falsely refused.
pub async fn redo_of_two_updates_of_one_page_keeps_the_second_state(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let cited = ItemId::new();
    // Run: two updates of the one page — one block, then two.
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(cite(page.id, vec![cited]));
    set.ops.push(cite(page.id, vec![cited, cited]));
    let run = s.apply(set, ts(T1)).await.unwrap();
    // Undo: both updates come off.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let pre = s.page(page.id).await.unwrap().expect("the page");
    assert!(pre.sections.is_empty(), "the updates came off");
    // Redo the undo run: oldest first, so the newer state lands last.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-11T13:00:00Z"),
    )
    .await
    .unwrap();
    let now = s.page(page.id).await.unwrap().expect("the page");
    // The version only ever goes up: create 1, the two updates 3, the undo 5,
    // the redo 7 — never restored.
    assert_eq!(now.version, 7, "both updates replayed");
    assert_eq!(
        now.sections[0].blocks[0].based_on,
        vec![cited, cited],
        "the newer state stands"
    );
}

/// A page refreshed after the retraction is kept: the undo of a create
/// retracts the block citing the item; a night refresh rewrites the page; the redo
/// brings the item back and leaves the refreshed page untouched — the retraction row
/// is marked undone alone, with no undo row and no returned record.
pub async fn redo_keeps_a_page_refreshed_after_the_retraction(s: &impl FullStore) {
    // The item, created in its own run.
    let mut item_set = ChangeSet::new(RunKind::Filing, None);
    item_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    let applied = s.apply(item_set, ts(T0)).await.unwrap();
    let item = applied.created(0).expect("created");
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A block citing the item.
    apply_one(s, cite(page.id, vec![item]), T0).await;
    // Undo the item's run: the item dies, the block goes with it in code (the
    // retraction row lands in the undo run).
    s.undo(UndoTarget::Run(applied.run), ts(T1)).await.unwrap();
    let retracted = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        retracted
            .sections
            .iter()
            .all(|section| section.blocks.is_empty()),
        "the block citing the undone item is gone"
    );
    // A night refresh rewrites the page.
    let other = create_item(s, "Camera upgrade", T1).await;
    apply_one(s, cite(page.id, vec![other]), T2).await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    let undo_run = newest_undo_run(s).await;
    // Redo the undo run: the item comes back; the refreshed page is untouched.
    let returned = s
        .undo(UndoTarget::Run(undo_run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    assert_ne!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the item is back"
    );
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        now.sections, refreshed.sections,
        "the refreshed page is untouched"
    );
    assert_eq!(
        returned.len(),
        1,
        "the kept retraction stays out of the returned records"
    );
    let rows = s.run_changes(undo_run).await.unwrap();
    assert_eq!(
        rows.len(),
        2,
        "no undo row was written for the kept retraction"
    );
    assert!(
        rows.iter().all(|row| row.undone_at.is_some()),
        "both rows are marked undone"
    );
}

/// An owner marker changed since refuses: the run updates an item and marks
/// the user; the undo clears the marker; a newer run marks another owner — the redo
/// re-applies the item row first and refuses on the marker, rolling the whole undo back.
pub async fn redo_refuses_an_owner_changed_since(s: &impl FullStore) {
    let owner = create_person(s, "Georgi", T0).await;
    let other = create_person(s, "Mira", T0).await;
    let item = create_item(s, "Buy a telescope", T0).await;
    // Run 1: an update of the item, then the user marking — the marker is the
    // second row the redo handles.
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(item_update(item, "noted"));
    set.ops.push(ChangeOp::SetOwner {
        owner: ItemRef::Existing(owner),
        reason: "the first self fact".to_string(),
    });
    let run = s.apply(set, ts(T1)).await.unwrap();
    // Undo: the marker is cleared, the update comes off.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert!(
        s.kv_get(ME_OWNER_KEY).await.unwrap().is_none(),
        "the marker is cleared"
    );
    let item_undone = s.item(item).await.unwrap().unwrap();
    // The marker is set since: a newer run marks another owner.
    let mut mark = ChangeSet::new(RunKind::Filing, None);
    mark.ops.push(ChangeOp::SetOwner {
        owner: ItemRef::Existing(other),
        reason: "a newer self fact".to_string(),
    });
    s.apply(mark, ts(T2)).await.unwrap();
    let kept = s
        .kv_get(ME_OWNER_KEY)
        .await
        .unwrap()
        .expect("the newer marker");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo the undo run: the item row is re-applied first, the marker refuses —
    // the whole undo is rolled back with it.
    let err = s
        .undo(
            UndoTarget::Run(newest_undo_run(s).await),
            ts("2026-12-11T13:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    assert_eq!(
        s.kv_get(ME_OWNER_KEY).await.unwrap().expect("the marker"),
        kept,
        "the newer marker stays"
    );
    let item_now = s.item(item).await.unwrap().unwrap();
    assert_eq!(item_now.body, item_undone.body, "the update rolled back");
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// A retraction does not lower a page's level: the page is made
/// sensitive after the retraction, keeping the retracted sections; the redo writes the
/// retracted sections back and keeps the Sensitive level — the level is out of the
/// checks and takes the stricter of the current one and the value being set.
pub async fn redo_keeps_a_page_made_sensitive_after_the_retraction(s: &impl FullStore) {
    // The item, created in its own run.
    let mut item_set = ChangeSet::new(RunKind::Filing, None);
    item_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    let applied = s.apply(item_set, ts(T0)).await.unwrap();
    let item = applied.created(0).expect("created");
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A block citing the item.
    apply_one(s, cite(page.id, vec![item]), T0).await;
    let filled = s.page(page.id).await.unwrap().expect("the page");
    // Undo the item's run: the item dies, the block goes with it in code.
    s.undo(UndoTarget::Run(applied.run), ts(T1)).await.unwrap();
    let retracted = s.page(page.id).await.unwrap().expect("the page");
    // The page is made sensitive, keeping the retracted sections.
    apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: retracted.sections.clone(),
            sensitivity: Sensitivity::Sensitive,
            archived: false,
            refreshed_at: None,
            reason: "the scope grew private".to_string(),
        },
        T2,
    )
    .await;
    let sensitive = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        sensitive.sensitivity,
        Sensitivity::Sensitive,
        "the page is sensitive"
    );
    // Redo the undo run: the item comes back; the sections go back, the level stays.
    s.undo(
        UndoTarget::Run(newest_undo_run(s).await),
        ts("2026-12-11T13:00:00Z"),
    )
    .await
    .unwrap();
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        now.sensitivity,
        Sensitivity::Sensitive,
        "the retraction does not lower the level"
    );
    assert_eq!(
        now.sections, filled.sections,
        "the retracted sections come back"
    );
    assert_ne!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the item is back"
    );
}

/// An undo whose only row is a kept retraction writes nothing: the
/// retraction row alone is undone, the page was refreshed since, so the row is kept —
/// the answer is `Changed`, not an empty undo run.
pub async fn undo_of_only_a_kept_retraction_is_a_changed(s: &impl FullStore) {
    // The item, created in its own run.
    let mut item_set = ChangeSet::new(RunKind::Filing, None);
    item_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    let applied = s.apply(item_set, ts(T0)).await.unwrap();
    let item = applied.created(0).expect("created");
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A block citing the item.
    apply_one(s, cite(page.id, vec![item]), T0).await;
    // Undo the item's run: the block goes with it (the retraction row lands in the undo run).
    s.undo(UndoTarget::Run(applied.run), ts(T1)).await.unwrap();
    let undo_run = newest_undo_run(s).await;
    let retract = s
        .run_changes(undo_run)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.page == Some(page.id))
        .expect("the retraction row");
    // A night refresh rewrites the page.
    let other = create_item(s, "Camera upgrade", T1).await;
    apply_one(s, cite(page.id, vec![other]), T2).await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Undo the retraction row alone: it is kept — nothing to write, so `Changed`.
    let err = s
        .undo(UndoTarget::Change(retract.id), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "no run written"
    );
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(now.sections, refreshed.sections, "the page is untouched");
}

/// An undo whose other rows are already redone writes nothing: the
/// mirrored create row was undone on its own (the item is back), the retraction row is
/// the only one left, it is kept — the answer is `Changed`, not an empty undo run.
pub async fn undo_of_a_run_whose_other_rows_are_redone_is_a_changed(s: &impl FullStore) {
    // The item, created in its own run.
    let mut item_set = ChangeSet::new(RunKind::Filing, None);
    item_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    let applied = s.apply(item_set, ts(T0)).await.unwrap();
    let item = applied.created(0).expect("created");
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A block citing the item.
    apply_one(s, cite(page.id, vec![item]), T0).await;
    // Undo the item's run: the retraction row lands in the undo run.
    s.undo(UndoTarget::Run(applied.run), ts(T1)).await.unwrap();
    let undo_run = newest_undo_run(s).await;
    let mirror = s
        .run_changes(undo_run)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.item == Some(item) && row.undoes_change.is_some())
        .expect("the mirrored create row");
    // Undo the mirrored create row alone: the item comes back.
    s.undo(UndoTarget::Change(mirror.id), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    // A night refresh rewrites the page.
    let other = create_item(s, "Camera upgrade", T1).await;
    apply_one(s, cite(page.id, vec![other]), T2).await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Undo the undo run: the only live row is the retraction — kept, nothing to write.
    let err = s
        .undo(UndoTarget::Run(undo_run), ts("2026-12-12T14:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "no run written"
    );
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(now.sections, refreshed.sections, "the page is untouched");
}
