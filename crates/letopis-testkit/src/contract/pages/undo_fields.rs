//! Contract: the page undo is field-wise — only the keys the change touched
//! are written back, the version never goes back, the sensitivity never lowers, and a
//! page row that came along with item changes never blocks: it keeps the newer page.
//! Registered under the `pages` group (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2, apply_one, create_item, make_page, update};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, PageId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{ArchiveBy, PageBlock, PageScope, PageSection};

/// The newest undo run.
async fn newest_undo_run(s: &impl FullStore) -> RunId {
    s.recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run
}

/// An update of page `id` citing `ids` in one block, refreshed.
fn cite(id: PageId, ids: Vec<ItemId>) -> ChangeOp {
    update(
        id,
        vec![PageBlock::new("likes black coffee", ids)],
        false,
        true,
    )
}

/// Undo of an archive keeps a later refresh: the archive row touched the flag
/// and who archived it, the refresh the sections and the refresh time — the keys do not
/// meet, so the undo reverts only its own and the refreshed sections stay.
pub async fn undo_of_an_archive_keeps_a_later_refresh(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // The archive: a page run, the dream's — the flag and who archived it.
    let archive_run = apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: vec![],
            sensitivity: Sensitivity::Normal,
            archived: true,
            refreshed_at: None,
            reason: "the scope went quiet".to_string(),
        },
        T1,
    )
    .await;
    let archived = s.page(page.id).await.unwrap().expect("the page");
    assert!(archived.archived);
    assert_eq!(
        archived.archived_by,
        Some(ArchiveBy::Dream),
        "a page run is the dream's"
    );
    // The later refresh keeps the page archived and fills it: its keys do not meet the
    // archive's.
    let other = create_item(s, "Camera upgrade", T0).await;
    apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: vec![PageSection {
                name: "Likes".to_string(),
                blocks: vec![PageBlock::new("likes the camera", vec![other])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: true,
            refreshed_at: Some(ts(T2)),
            reason: "refreshed".to_string(),
        },
        T2,
    )
    .await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    // Undo the archive: only its own keys revert.
    s.undo(UndoTarget::Run(archive_run.run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert!(!now.archived, "the archive flag reverts");
    assert_eq!(now.archived_by, None, "who archived it reverts");
    assert_eq!(now.sections, refreshed.sections, "the later refresh stays");
    assert_eq!(now.version, 4, "the version moves up, never back");
}

/// Undo of a refresh is blocked by a newer refresh: both touched the sections,
/// and the newer one is named. Nothing is written.
pub async fn undo_of_a_refresh_is_blocked_by_a_newer_refresh(s: &impl FullStore) {
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let a = create_item(s, "Buy a telescope", T0).await;
    let first = apply_one(s, cite(page.id, vec![a]), T1).await;
    let b = create_item(s, "Camera upgrade", T1).await;
    let second = apply_one(s, cite(page.id, vec![b]), T2).await;
    let kept = s.page(page.id).await.unwrap().expect("the page");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    let err = s
        .undo(UndoTarget::Run(first.run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap_err();
    let StoreError::Changed { later: Some(l), .. } = &err else {
        panic!("a newer refresh blocks: {err:?}");
    };
    assert_eq!(l.run, second.run, "the newer refresh is named");
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        now.sections, kept.sections,
        "the page keeps the newer state"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// Undo of a page change never lowers the version or the sensitivity: the
/// sensitivity takes the stricter of the current one and the value being set, and the
/// version moves up, never back.
pub async fn undo_of_a_page_change_never_lowers_the_version_or_sensitivity(s: &impl FullStore) {
    let page = make_page(s, "How am I?", PageScope::Me, T0).await;
    let a = create_item(s, "Blood pressure", T0).await;
    let raised = apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: vec![PageSection {
                name: "Health".to_string(),
                blocks: vec![PageBlock::new("blood pressure", vec![a])],
            }],
            sensitivity: Sensitivity::Sensitive,
            archived: false,
            refreshed_at: Some(ts(T1)),
            reason: "the scope grew private".to_string(),
        },
        T1,
    )
    .await;
    s.undo(UndoTarget::Run(raised.run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        now.sensitivity,
        Sensitivity::Sensitive,
        "the level never lowers through undo"
    );
    assert_eq!(now.version, 3, "the version moves up, never back");
    assert!(now.sections.is_empty(), "the sections revert");
    assert_eq!(now.refreshed_at, None, "the refresh time reverts");
}

/// Undo of a remove keeps a page refreshed since: the item comes back; the
/// retraction row came along with item changes, so it never blocks — the refreshed page
/// stays and no undo row is written for it.
pub async fn undo_of_a_remove_keeps_a_page_refreshed_since(s: &impl FullStore) {
    let item = create_item(s, "Buy a telescope", T0).await;
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    apply_one(s, cite(page.id, vec![item]), T0).await;
    // The item dies in a filing run: the retraction row comes along with it.
    let mut kill = ChangeSet::new(RunKind::Filing, None);
    kill.ops.push(ChangeOp::Remove {
        id: item,
        reason: "a duplicate".to_string(),
    });
    let applied = s.apply(kill, ts(T1)).await.unwrap();
    let retracted = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        retracted.sections.is_empty(),
        "the block citing the item went with it"
    );
    // A night refresh rewrites the page.
    let other = create_item(s, "Camera upgrade", T1).await;
    apply_one(s, cite(page.id, vec![other]), T2).await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    // Undo the killing run: the item comes back; the retraction row keeps the newer
    // page — the newer sections are neither side of the row's diff.
    s.undo(UndoTarget::Run(applied.run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    let item_now = s.item(item).await.unwrap().expect("the item");
    assert_ne!(item_now.status, ItemStatus::Removed, "the item comes back");
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(now.sections, refreshed.sections, "the refreshed page stays");
    // The undo run wrote one row: the item mirror; the retraction was kept.
    let rows = s.run_changes(newest_undo_run(s).await).await.unwrap();
    assert_eq!(rows.len(), 1, "only the item row was mirrored");
    let undo_rows = s.run_changes(applied.run).await.unwrap();
    assert!(
        undo_rows.iter().all(|row| row.undone_at.is_some()),
        "both rows are marked undone"
    );
}

/// A real refresh sets `refreshed_at` from the clock with nanoseconds; the columns keep
/// microseconds. Undo and redo both succeed: the comparison truncates.
pub async fn undo_of_a_refresh_with_a_real_clock_time(s: &impl FullStore) {
    let real = "2026-12-08T14:00:00.123456789Z";
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let a = create_item(s, "Buy a telescope", T0).await;
    let sections = vec![PageSection {
        name: "Likes".to_string(),
        blocks: vec![PageBlock::new("likes black coffee", vec![a])],
    }];
    let refresh = apply_one(
        s,
        ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: sections.clone(),
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(ts(real)),
            reason: "refreshed".to_string(),
        },
        real,
    )
    .await;
    // Undo: the nanosecond time in the op equals the microsecond one in the column.
    s.undo(UndoTarget::Run(refresh.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    let undone = s.page(page.id).await.unwrap().expect("the page");
    assert!(undone.sections.is_empty(), "the sections come back");
    assert_eq!(undone.refreshed_at, None);
    // Redo: the sections go back.
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T16:00:00Z"))
        .await
        .unwrap();
    let redone = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        redone.sections, sections,
        "the sections come back on the redo"
    );
}

/// A refresh that came along with item changes never blocks — but with the clock time
/// truncated it must really go back, not be "kept".
pub async fn undo_of_a_mixed_refresh_with_a_real_clock_time_goes_back(s: &impl FullStore) {
    let real = "2026-12-08T14:00:00.123456789Z";
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![ItemId::new()])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(real)),
        reason: "refreshed".to_string(),
    });
    let applied = s.apply(set, ts(real)).await.unwrap();
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(refreshed.sections[0].blocks.len(), 1);
    // Undo: the page row came along with item changes — it must really go back, not be
    // "kept": the truncated clock time equals the column's.
    s.undo(UndoTarget::Run(applied.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    let undone = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        undone.sections.is_empty(),
        "the page really goes back, it is not kept"
    );
    assert_eq!(undone.refreshed_at, None);
}

/// An item timestamp field a patch can set: `due_time` with a real clock fraction. The
/// undo and the redo both succeed — the comparison truncates to microseconds.
pub async fn undo_of_a_due_time_with_a_real_clock_time(s: &impl FullStore) {
    let item = create_item(s, "Fix the welder", T0).await;
    let due = jiff::civil::Date::new(2026, 12, 9).unwrap();
    let applied = apply_one(
        s,
        ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                due: Some(Some(due)),
                due_time: Some(Some(
                    jiff::civil::Time::new(10, 30, 15, 123_456_789).unwrap(),
                )),
                ..ItemPatch::default()
            },
            reason: "the welder waits".to_string(),
        },
        T1,
    )
    .await;
    let set_now = s.item(item).await.unwrap().expect("the item");
    assert_eq!(set_now.due, Some(due));
    // Undo: the due and the time come back; the truncated fraction equals the column's.
    s.undo(UndoTarget::Run(applied.run), ts("2026-12-08T15:00:00Z"))
        .await
        .unwrap();
    let undone = s.item(item).await.unwrap().expect("the item");
    assert_eq!(undone.due, None, "the due comes back");
    assert_eq!(undone.due_time, None);
    // Redo: the due and the time go back, truncated to what the columns keep.
    let undo_run = newest_undo_run(s).await;
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-08T16:00:00Z"))
        .await
        .unwrap();
    let redone = s.item(item).await.unwrap().expect("the item");
    assert_eq!(redone.due, Some(due));
    assert_eq!(
        redone.due_time,
        Some(jiff::civil::Time::new(10, 30, 15, 123_456_000).unwrap()),
        "the time comes back truncated to microseconds"
    );
}

/// A redo of a page row that came along with item changes: a run with a
/// Remove and its page retraction, undone, the page refreshed since; the redo succeeds —
/// the item is removed again, the newer page stays as it is, and no undo row is written
/// for the page.
pub async fn redo_of_a_mixed_run_refresh_keeps_the_newer_page(s: &impl FullStore) {
    let item = create_item(s, "Buy a telescope", T0).await;
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    apply_one(s, cite(page.id, vec![item]), T0).await;
    // The run: the remove and its retraction, logged together.
    let mut kill = ChangeSet::new(RunKind::Filing, None);
    kill.ops.push(ChangeOp::Remove {
        id: item,
        reason: "a duplicate".to_string(),
    });
    let applied = s.apply(kill, ts(T1)).await.unwrap();
    // Undo: the item comes back and the retraction's sections come back with it.
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    // A night refresh rewrites the page.
    let other = create_item(s, "Camera upgrade", T1).await;
    apply_one(s, cite(page.id, vec![other]), T2).await;
    let refreshed = s.page(page.id).await.unwrap().expect("the page");
    let undo_run = newest_undo_run(s).await;
    // Redo: the item is removed again; the retraction's undo row keeps the newer page.
    s.undo(UndoTarget::Run(undo_run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    let item_now = s.item(item).await.unwrap().expect("the item");
    assert_eq!(
        item_now.status,
        ItemStatus::Removed,
        "the item is removed again"
    );
    let now = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        now.sections, refreshed.sections,
        "the newer page stays as it is"
    );
    // No undo row was written for the page in the redo: only the item mirror.
    let redo_run = newest_undo_run(s).await;
    let rows = s.run_changes(redo_run).await.unwrap();
    assert_eq!(rows.len(), 1, "only the item row was mirrored");
    let retract = s
        .run_changes(applied.run)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.page == Some(page.id))
        .expect("the retraction row");
    assert!(
        retract.undone_at.is_some(),
        "the retraction row is marked undone"
    );
}
