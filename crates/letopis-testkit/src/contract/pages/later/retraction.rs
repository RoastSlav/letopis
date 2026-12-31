//! The retraction hook tests: a block goes in code when the items behind it die —
//! in the killing run, on the archived page, on a supersede, in the undo of a create,
//! and the op index the retraction row takes. Registered under the `pages` group
//! (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2, create_decision, create_item, make_page};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope};

/// The retraction hook: a block whose every cited item is removed goes in code,
/// no model call; a block citing dead items beside live ones is flagged. Both are
/// logged as rows of the run that killed the items, and undoing that run restores them.
pub async fn retraction_removes_blocks_of_dead_items(s: &impl FullStore) {
    // An item and a page whose block cites it and a live one.
    let dead = create_item(s, "Buy a telescope", T0).await;
    let live = create_item(s, "Camera upgrade", T0).await;
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![
                PageBlock::new("the telescope waits on money", vec![dead]),
                PageBlock::new("the camera waits too", vec![dead, live]),
            ],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T0)),
        reason: "the first build".to_string(),
    });
    s.apply(set, ts(T0)).await.unwrap();
    // The item dies in a filing run: the block citing only it goes, the other is flagged.
    let mut kill = ChangeSet::new(RunKind::Filing, None);
    kill.ops.push(ChangeOp::Remove {
        id: dead,
        reason: "a duplicate".to_string(),
    });
    let applied = s.apply(kill, ts(T1)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        page.sections[0].blocks.len(),
        1,
        "the fully dead block is gone without a model call"
    );
    assert_eq!(page.sections[0].blocks[0].based_on, vec![dead, live]);
    assert!(
        page.sections[0].blocks[0].flagged,
        "the mixed block is flagged"
    );
    // The retraction is logged as a row of the killing run…
    let rows = s.run_changes(applied.run).await.unwrap();
    assert_eq!(rows.len(), 2, "the removal and the retraction");
    assert!(rows.iter().any(|r| r.page == Some(page.id)));
    // …and undoing the run brings the block back.
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert_eq!(
        page.sections[0].blocks.len(),
        2,
        "the undo restored the block"
    );
    assert!(!page.sections[0].blocks[0].flagged);
    // A superseded decision retracts too.
    let decision = create_decision(s, "Take the bus", T0).await;
    let mut supersede = ChangeSet::new(RunKind::Check, None);
    supersede.ops.push(ChangeOp::Update {
        id: decision,
        patch: ItemPatch {
            status: Some(ItemStatus::Superseded),
            ..ItemPatch::default()
        },
        reason: "a newer decision replaces it".to_string(),
    });
    s.apply(supersede, ts(T1)).await.unwrap();
    // (No page cites the decision: nothing retracted, the run still applied.)
    assert!(s.page(page.id).await.unwrap().is_some());
}

/// The retraction reaches archived pages too — a dead citation is
/// retracted whatever the page's archive state, and the page stays archived.
pub async fn retraction_reaches_archived_pages(s: &impl FullStore) {
    let dead = create_item(s, "Buy a telescope", T0).await;
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    // A block citing the item.
    let mut fill = ChangeSet::new(RunKind::Page, None);
    fill.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![PageBlock::new("the telescope waits on money", vec![dead])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T0)),
        reason: "the first build".to_string(),
    });
    s.apply(fill, ts(T0)).await.unwrap();
    // The page is archived (a page run, as the dream's state rule does).
    let filled = s.page(page.id).await.unwrap().expect("the page");
    let mut archive = ChangeSet::new(RunKind::Page, None);
    archive.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: filled.sections.clone(),
        sensitivity: Sensitivity::Normal,
        archived: true,
        refreshed_at: Some(ts(T0)),
        reason: "no open items are left in its scope".to_string(),
    });
    s.apply(archive, ts(T1)).await.unwrap();
    // The item dies: the block is retracted from the archived page too.
    let mut kill = ChangeSet::new(RunKind::Filing, None);
    kill.ops.push(ChangeOp::Remove {
        id: dead,
        reason: "a duplicate".to_string(),
    });
    s.apply(kill, ts(T2)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert!(page.archived, "the page stays archived");
    assert!(
        page.sections.is_empty(),
        "the dead block was retracted from the archived page: {:?}",
        page.sections
    );
}

/// A superseded item retracts the blocks citing it, like a removed one.
pub async fn retraction_follows_supersede(s: &impl FullStore) {
    let decision = create_decision(s, "Take the bus", T0).await;
    let page = make_page(s, "Which way to work?", PageScope::Me, T0).await;
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Decisions".to_string(),
            blocks: vec![PageBlock::new("the bus was the plan", vec![decision])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T0)),
        reason: "the first build".to_string(),
    });
    s.apply(set, ts(T0)).await.unwrap();
    let mut supersede = ChangeSet::new(RunKind::Check, None);
    supersede.ops.push(ChangeOp::Update {
        id: decision,
        patch: ItemPatch {
            status: Some(ItemStatus::Superseded),
            ..ItemPatch::default()
        },
        reason: "the train won".to_string(),
    });
    s.apply(supersede, ts(T1)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        page.sections.is_empty(),
        "the block citing the superseded decision is gone"
    );
}

/// The retraction rows' op indices count the rows this pass pushed, not every page it
/// walked: a page citing nothing dead takes no index. Three pages, one scope each —
/// `first` cites a live item and is refreshed last, so it leads the pass and is never
/// edited; `mid` and `late` cite the removed item, `mid` newer than `late`. The two
/// retraction rows take the set's op count and the op count + 1, each matched to its
/// page. Undo and redo of the run still put the pages back and take them again.
pub async fn a_retraction_row_takes_the_next_op_index(s: &impl FullStore) {
    let dead = create_item(s, "Buy a telescope", T0).await;
    let live = create_item(s, "Camera upgrade", T0).await;
    let first = make_page(
        s,
        "What is waiting on money?",
        PageScope::WaitingOn {
            value: "money".to_string(),
        },
        T0,
    )
    .await;
    let mid = make_page(
        s,
        "What is waiting on the bus?",
        PageScope::WaitingOn {
            value: "bus".to_string(),
        },
        T0,
    )
    .await;
    let late = make_page(
        s,
        "What is waiting on the train?",
        PageScope::WaitingOn {
            value: "train".to_string(),
        },
        T0,
    )
    .await;
    // The fill times decide the pass order (newest update first): `late` at T0,
    // `mid` at T1, `first` at T2 — `first` leads the pass, cites nothing dead and
    // takes no index; `mid` is edited first, `late` second.
    let mut fill_late = ChangeSet::new(RunKind::Page, None);
    fill_late.ops.push(ChangeOp::UpdatePage {
        id: late.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![PageBlock::new("the telescope waits on money", vec![dead])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: None,
        reason: "the first build".to_string(),
    });
    s.apply(fill_late, ts(T0)).await.unwrap();
    let mut fill_mid = ChangeSet::new(RunKind::Page, None);
    fill_mid.ops.push(ChangeOp::UpdatePage {
        id: mid.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![PageBlock::new("the bus waits on money", vec![dead])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T1)),
        reason: "the first build".to_string(),
    });
    s.apply(fill_mid, ts(T1)).await.unwrap();
    let mut fill_first = ChangeSet::new(RunKind::Page, None);
    fill_first.ops.push(ChangeOp::UpdatePage {
        id: first.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![PageBlock::new("the camera waits too", vec![live])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T2)),
        reason: "the first build".to_string(),
    });
    s.apply(fill_first, ts(T2)).await.unwrap();
    // The item dies: `first` is walked first and skipped, `mid` and `late` are
    // retracted in that order.
    let mut kill = ChangeSet::new(RunKind::Filing, None);
    kill.ops.push(ChangeOp::Remove {
        id: dead,
        reason: "a duplicate".to_string(),
    });
    let set_op_count = kill.ops.len();
    let applied = s.apply(kill, ts("2026-12-10T13:00:00Z")).await.unwrap();
    assert_eq!(
        applied.changes.len(),
        3,
        "the removal and the two retractions"
    );
    assert_eq!(
        applied.changes[1].op_index, set_op_count,
        "the first retraction takes the set's op count"
    );
    assert_eq!(
        applied.changes[2].op_index,
        set_op_count + 1,
        "the second retraction takes the next index after it"
    );
    assert_eq!(applied.changes[1].item, None, "a retraction names no item");
    // Each row matches its page: the later-updated page is retracted first.
    let rows = s.run_changes(applied.run).await.unwrap();
    let page_of = |index: usize| {
        let change = applied.changes[index]
            .change
            .expect("the retraction wrote a row");
        rows.iter()
            .find(|row| row.id == change)
            .expect("the row is among the run's changes")
            .page
    };
    assert_eq!(
        page_of(1),
        Some(mid.id),
        "the newer edited page is retracted first"
    );
    assert_eq!(
        page_of(2),
        Some(late.id),
        "the older edited page is retracted second"
    );
    let first_page = s.page(first.id).await.unwrap().expect("the page");
    assert_eq!(
        first_page.sections[0].blocks.len(),
        1,
        "the page leading the pass is never edited"
    );
    for page_id in [mid.id, late.id] {
        let page = s.page(page_id).await.unwrap().expect("the page");
        assert!(
            page.sections.is_empty(),
            "the dead block is retracted from {page_id}"
        );
    }
    // Undo: the retractions' before-images put the blocks back.
    s.undo(UndoTarget::Run(applied.run), ts("2026-12-11T13:00:00Z"))
        .await
        .unwrap();
    for page_id in [mid.id, late.id] {
        let page = s.page(page_id).await.unwrap().expect("the page");
        assert_eq!(
            page.sections[0].blocks.len(),
            1,
            "the undo restored the retracted block on {page_id}"
        );
        assert_eq!(page.sections[0].blocks[0].based_on, vec![dead]);
    }
    // Redo: undo the undo run — the blocks are retracted again.
    let undo_runs = s.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
    assert_eq!(undo_runs.len(), 1, "the undo run");
    s.undo(
        UndoTarget::Run(undo_runs[0].run),
        ts("2026-12-12T14:00:00Z"),
    )
    .await
    .unwrap();
    for page_id in [mid.id, late.id] {
        let page = s.page(page_id).await.unwrap().expect("the page");
        assert!(
            page.sections.is_empty(),
            "the redo retracted the block again on {page_id}"
        );
    }
}

/// Undoing the run that created an item retracts the blocks citing it:
/// the item dies in the undo, the block goes with it in code — no model call — and
/// the retraction is logged as a row of the undo run, so undoing the undo restores it.
pub async fn undo_of_a_create_retracts_the_blocks_citing_it(s: &impl FullStore) {
    // The item, created in its own run.
    let mut item_set = ChangeSet::new(RunKind::Filing, None);
    item_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Intention, "Buy a telescope"),
        reason: "said".to_string(),
    });
    let item_run = s.apply(item_set, ts(T0)).await.unwrap();
    let item = item_run.created(0).expect("the create");
    // A page whose block cites it.
    let page = make_page(s, "What is waiting on money?", PageScope::Me, T0).await;
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![letopis_core::pages::PageSection {
            name: "Waiting".to_string(),
            blocks: vec![PageBlock::new("the telescope waits on money", vec![item])],
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(ts(T0)),
        reason: "the first build".to_string(),
    });
    s.apply(set, ts(T0)).await.unwrap();
    // Undo the item's run: the item dies, the block goes with it in code.
    s.undo(UndoTarget::Run(item_run.run), ts(T1)).await.unwrap();
    let page = s.page(page.id).await.unwrap().expect("the page");
    assert!(
        page.sections.is_empty(),
        "the block citing the undone item is gone, without a model call"
    );
    // The retraction is a row of the undo run, logged like any change.
    let undo_runs = s.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
    assert_eq!(undo_runs.len(), 1, "the undo run");
    let rows = s.run_changes(undo_runs[0].run).await.unwrap();
    assert!(
        rows.iter().any(|r| r.page == Some(page.id)),
        "the retraction is logged as a row of the undo run"
    );
}
