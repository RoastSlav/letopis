//! Contract: undoing an undo — the redo direction. A created item comes back
//! exactly as the undo found it, the rows replay oldest first, and the retraction an undo
//! made of a create stays retracted only while the create stays undone. Registered in the
//! `knowledge` group.

use super::super::{FullStore, T1, T2, T3, apply_ops};
use super::update;
use crate::fixtures::{create, ts};
use letopis_core::change::{
    AppliedRun, ChangeOp, ChangeRecord, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::RunId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope, PageSection};

mod evidence;
mod links;
pub use evidence::*;
pub use links::*;

/// Applies a one-create set of `run` at `at`.
async fn apply_create(s: &impl FullStore, draft: ItemDraft, run: RunKind, at: &str) -> AppliedRun {
    let set = ChangeSet {
        run,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        role: None,
        model: None,
    };
    s.apply(set, ts(at)).await.unwrap()
}

/// The newest undo run.
async fn newest_undo_run(s: &impl FullStore) -> RunId {
    s.recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run
}

/// The single row of the newest undo run.
async fn newest_undo_row(s: &impl FullStore) -> ChangeRecord {
    let rows = s.run_changes(newest_undo_run(s).await).await.unwrap();
    assert_eq!(rows.len(), 1, "the undo run has one row");
    rows.into_iter().next().expect("the row")
}

/// Undoing an undo brings a created item back exactly as the undo found it:
/// every field but `updated_at` (changes that one), then the first run undone
/// again → removed, redone → back, and the redo run undone → removed.
pub async fn redo_of_a_create_brings_the_item_back_as_it_was(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy a telescope");
    draft.body = "the seller ships on Friday".into();
    draft.url = Some("https://example.com/telescope".into());
    draft.topics = vec![crate::fixtures::topic("home-lab")];
    draft.sensitivity = Sensitivity::Sensitive;
    let applied = apply_create(s, draft, RunKind::Filing, T1).await;
    let item = applied.created(0).expect("created");
    let as_created = s.item(item).await.unwrap().unwrap();

    // Undo: the item is removed.
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );

    // Redo: undo the undo row — the item comes back as it was.
    let u = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    let mut back = s.item(item).await.unwrap().unwrap();
    back.updated_at = as_created.updated_at;
    back.captures.clear();
    let mut expected = as_created.clone();
    expected.captures.clear();
    assert_eq!(
        back, expected,
        "the item comes back exactly as the undo found it"
    );

    // After the first redo: undo the first run again → removed…
    s.undo(UndoTarget::Run(applied.run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    // …redo → back…
    let u_again = newest_undo_row(s).await;
    s.undo(UndoTarget::Change(u_again.id), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    assert_ne!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the item is back"
    );
    // …then undo the redo run → removed.
    let redo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(redo_run), ts("2026-12-08T16:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
}

/// A single change redoes exactly that row: one create row's undo undone brings
/// only its item back; the other create stays removed and its change row stays marked.
pub async fn redo_of_one_create_change_brings_only_that_item_back(s: &impl FullStore) {
    let applied = apply_ops(
        s,
        RunKind::Filing,
        vec![
            create(ItemKind::Task, "Buy a telescope", &[]),
            create(ItemKind::Note, "Camera upgrade", &[]),
        ],
        T1,
    )
    .await;
    let a = applied.created(0).expect("the first create");
    let b = applied.created(1).expect("the second create");
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    assert_eq!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );

    // Redo one row only: the undo row of the first create.
    let rows = s.run_changes(newest_undo_run(s).await).await.unwrap();
    let u = rows
        .iter()
        .find(|row| row.item == Some(a))
        .expect("the first create's undo row")
        .clone();
    s.undo(UndoTarget::Change(u.id), ts(T3)).await.unwrap();
    assert_ne!(
        s.item(a).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the one redo brings its item back"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the other create stays removed"
    );
    // The marks: the first create row is in effect again, the second stays marked.
    let rows = s.run_changes(applied.run).await.unwrap();
    let first = rows
        .iter()
        .find(|row| row.item == Some(a))
        .expect("the first row");
    let second = rows
        .iter()
        .find(|row| row.item == Some(b))
        .expect("the second row");
    assert_eq!(first.undone_at, None, "the redo row is back in effect");
    assert!(second.undone_at.is_some(), "the other row stays undone");
}

/// A redo replays two updates of one item oldest first: the update run comes
/// back with its newest change last, so the item ends on the newer value.
pub async fn redo_replays_two_updates_of_one_item_in_order(s: &impl FullStore) {
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Task, "Buy a telescope", &[])],
        "2026-12-08T10:00:00Z",
    )
    .await;
    let item = created.created(0).expect("created");
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![
            update(
                item,
                ItemPatch {
                    body: Some("one".into()),
                    ..ItemPatch::default()
                },
            ),
            update(
                item,
                ItemPatch {
                    body: Some("two".into()),
                    ..ItemPatch::default()
                },
            ),
        ],
        T1,
    )
    .await;
    // Undo: both updates come off, the body is the original.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    assert_eq!(s.item(item).await.unwrap().unwrap().body, "");
    // Redo the undo run: oldest first, so the newer update lands last.
    s.undo(UndoTarget::Run(newest_undo_run(s).await), ts(T3))
        .await
        .unwrap();
    assert_eq!(
        s.item(item).await.unwrap().unwrap().body,
        "two",
        "the updates replay in order, newest last"
    );
}

/// A re-applied run leaves the page blocks its mirrored page rows restore: the undo of a create retracted the block citing it, and redoing the undo
/// run brings the item back and the block with it.
pub async fn redo_of_a_create_leaves_the_retracted_blocks_restored(s: &impl FullStore) {
    let applied = apply_create(
        s,
        ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        RunKind::Filing,
        "2026-12-08T10:00:00Z",
    )
    .await;
    let item = applied.created(0).expect("created");
    // A page whose block cites the item.
    let page_set = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::CreatePage {
            question: "What is waiting on money?".into(),
            scope: PageScope::Me,
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "the dream found a pattern".into(),
        }],
        role: None,
        model: None,
    };
    s.apply(page_set, ts("2026-12-08T10:00:00Z")).await.unwrap();
    let page = s
        .page_by_scope(&PageScope::Me)
        .await
        .unwrap()
        .expect("created");
    let fill = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: vec![PageSection {
                name: "Waiting".to_string(),
                blocks: vec![PageBlock::new("the telescope waits on money", vec![item])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(ts("2026-12-08T10:00:00Z")),
            reason: "the first build".to_string(),
        }],
        role: None,
        model: None,
    };
    s.apply(fill, ts("2026-12-08T10:00:00Z")).await.unwrap();
    // Undo the item's run: the item dies, the block goes with it in code.
    s.undo(UndoTarget::Run(applied.run), ts(T1)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        page.sections.is_empty(),
        "the block citing the undone item is gone"
    );
    // Redo the undo run: the item comes back and the block is restored.
    s.undo(UndoTarget::Run(newest_undo_run(s).await), ts(T2))
        .await
        .unwrap();
    assert_ne!(
        s.item(item).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "the item is back"
    );
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        page.sections[0].blocks.len(),
        1,
        "the mirrored page row restores the block"
    );
    assert_eq!(page.sections[0].blocks[0].based_on, vec![item]);
    assert!(!page.sections[0].blocks[0].flagged);
}

/// A refused redo writes nothing: a two-item create undone, the SECOND item's
/// status set back to open with a user update, the redo of the undo run is `Changed` —
/// the first row's restore was written and rolled back with it: the first item is still
/// the removed one, the second keeps the update, no run was added and no `undone_at`
/// moved.
pub async fn redo_refuses_an_item_changed_since_and_writes_nothing(s: &impl FullStore) {
    let run = apply_ops(
        s,
        RunKind::Filing,
        vec![
            create(ItemKind::Task, "Buy a telescope", &[]),
            create(ItemKind::Task, "Camera upgrade", &[]),
        ],
        T1,
    )
    .await;
    let a = run.created(0).expect("the first create");
    let b = run.created(1).expect("the second create");
    // Undo: both items removed.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    let undo_run = newest_undo_run(s).await;
    let removed_a = s.item(a).await.unwrap().unwrap();
    // A user update sets the SECOND item's status back to open while the undo stands.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            b,
            ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
        )],
        T3,
    )
    .await;
    let touched_b = s.item(b).await.unwrap().unwrap();
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    // Redo the undo run: the first row passes and is written, the second refuses —
    // the whole undo is rolled back with it.
    let err = s
        .undo(UndoTarget::Run(undo_run), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    // The first item is still the removed one — its restore rolled back; the second
    // keeps the user's update.
    assert_eq!(
        s.item(a).await.unwrap().unwrap(),
        removed_a,
        "the first item is still the removed one"
    );
    assert_eq!(
        s.item(b).await.unwrap().unwrap(),
        touched_b,
        "the second item keeps the update"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
    // No `undone_at` moved: the create rows stay marked, the undo rows stay live.
    let rows = s.run_changes(run.run).await.unwrap();
    assert!(
        rows.iter().all(|row| row.undone_at.is_some()),
        "the create rows stay undone"
    );
    let undo_rows = s.run_changes(undo_run).await.unwrap();
    assert!(
        undo_rows.iter().all(|row| row.undone_at.is_none()),
        "the undo rows stay live"
    );
}

/// A refused redo for an undone update: the update undone, another user update
/// lands, the redo of the undo row is `Changed` and the item keeps the newer work.
pub async fn redo_refuses_an_item_status_changed_while_undone(s: &impl FullStore) {
    let created = apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Task, "Buy a telescope", &[])],
        "2026-12-08T10:00:00Z",
    )
    .await;
    let item = created.created(0).expect("created");
    let run = apply_ops(
        s,
        RunKind::Check,
        vec![update(
            item,
            ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
        )],
        T1,
    )
    .await;
    // Undo: the status comes back; another user update lands on top of it.
    s.undo(UndoTarget::Run(run.run), ts(T2)).await.unwrap();
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            item,
            ItemPatch {
                status: Some(ItemStatus::Dropped),
                ..ItemPatch::default()
            },
        )],
        T3,
    )
    .await;
    let kept = s.item(item).await.unwrap().unwrap();
    assert_eq!(kept.status, ItemStatus::Dropped);
    // Redo the undo row: refused — the status changed while the undo stood.
    let u = newest_undo_row(s).await;
    let err = s
        .undo(UndoTarget::Change(u.id), ts("2026-12-08T14:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Changed { .. }), "{err:?}");
    assert_eq!(
        s.item(item).await.unwrap().unwrap(),
        kept,
        "the item keeps the newer work"
    );
}
