//! Contract: the correction metrics, pinned in both stores — the week
//! buckets, the 7-day window, the exclusive categories and the exclusions the
//! quality numbers promise.

use super::{FullStore, apply_ops};
use crate::fixtures::{create, ts};
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::{ItemKind, Provenance};
/// An attributed `Filing` run that creates an item, the user's next message changing
/// its kind (another filing run), an untouched item and an undone one: the week
/// counts one created-edit and one created-undone, the untouched one kept.
pub async fn correction_metrics_counts_edited_and_undone(s: &impl FullStore) {
    let attributed = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("test-model".to_string()),
    };
    // The model files a task.
    let filed = s
        .apply(
            attributed(vec![create(
                ItemKind::Task,
                "Fix the welder pump",
                &["home"],
            )]),
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let task = filed.created(0).unwrap();
    // The user's next message changes its kind: an edit.
    s.apply(
        attributed(vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                kind: Some(ItemKind::Intention),
                ..ItemPatch::default()
            },
            reason: "the owner says it is an intention".to_string(),
        }]),
        ts("2026-12-08T11:00:00Z"),
    )
    .await
    .unwrap();
    // Another task, untouched for the whole window: kept.
    s.apply(
        attributed(vec![create(ItemKind::Task, "Water the plants", &[])]),
        ts("2026-12-08T10:30:00Z"),
    )
    .await
    .unwrap();
    // A third task, undone the same day: undone.
    let undone_run = s
        .apply(
            attributed(vec![create(ItemKind::Task, "Call the dentist", &[])]),
            ts("2026-12-08T12:00:00Z"),
        )
        .await
        .unwrap();
    s.undo(UndoTarget::Run(undone_run.run), ts("2026-12-08T12:30:00Z"))
        .await
        .unwrap();
    // A run without an attribution (a user run) files nothing counted here.
    apply_ops(
        s,
        RunKind::User,
        vec![create(ItemKind::Note, "A user note", &[])],
        "2026-12-08T13:00:00Z",
    )
    .await;

    let metrics = s
        .correction_metrics(ts("2026-12-01T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(metrics.len(), 1, "only the attributed role and model");
    let week = &metrics[0];
    assert_eq!(week.role, "quick_pass");
    assert_eq!(week.model, "test-model");
    assert_eq!(
        week.week.to_string(),
        "2026-12-07",
        "the Monday of the ISO week"
    );
    assert_eq!(week.created, 3, "the three model-created tasks");
    assert_eq!(week.edited, 1, "the kind change counts as an edit");
    assert_eq!(week.undone, 1, "the undone filing counts");
}

/// The week buckets are UTC weeks (the memory store's `monday_utc`): a create at
/// Sunday 23:30 UTC belongs to the ISO week that began on the Monday before it —
/// not to the week its local-day reading would suggest. Both stores bucket the
/// same instant the same way.
pub async fn correction_metrics_weeks_are_utc(s: &impl FullStore) {
    // 2026-12-13 is a Sunday; its ISO week began on Monday 2026-12-07.
    let filed = s
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![create(ItemKind::Task, "Fix the welder pump", &[])],
                role: Some("quick_pass".to_string()),
                model: Some("test-model".to_string()),
            },
            ts("2026-12-13T23:30:00Z"),
        )
        .await
        .unwrap();
    let _ = filed.created(0).unwrap();
    let metrics = s
        .correction_metrics(ts("2026-12-01T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(metrics.len(), 1);
    assert_eq!(
        metrics[0].week.to_string(),
        "2026-12-07",
        "Sunday 23:30 UTC lands in the week that began the Monday before"
    );
    assert_eq!(metrics[0].created, 1);
}

/// The categories are exclusive: an item that was edited and then removed counts
/// as undone only — never as an edit as well (`edited AND NOT undone`).
pub async fn correction_metrics_edited_then_removed_counts_undone_only(s: &impl FullStore) {
    let attributed = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("test-model".to_string()),
    };
    let filed = s
        .apply(
            attributed(vec![create(ItemKind::Task, "Fix the welder pump", &[])]),
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let task = filed.created(0).unwrap();
    // The user's message edits it…
    s.apply(
        attributed(vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                title: Some("Fix the welder pump (again)".to_string()),
                ..ItemPatch::default()
            },
            reason: "the owner corrects it".to_string(),
        }]),
        ts("2026-12-08T11:00:00Z"),
    )
    .await
    .unwrap();
    // …and then removes it.
    s.apply(
        attributed(vec![ChangeOp::Remove {
            id: task,
            reason: "never mind".to_string(),
        }]),
        ts("2026-12-08T12:00:00Z"),
    )
    .await
    .unwrap();

    let metrics = s
        .correction_metrics(ts("2026-12-01T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].created, 1);
    assert_eq!(
        metrics[0].edited, 0,
        "edited then removed counts as undone only"
    );
    assert_eq!(metrics[0].undone, 1);
}

/// The metric rules, pinned in both stores: an edit on day 8 is outside the
/// 7-day window; a review-answer edit does not count; an edit of a `Confirmed`
/// item does not count; a user-run remove counts as undone; an undone edit row
/// does not count; a create before `since` does not count; a check-role run
/// forms its own (role, model, week) group.
pub async fn correction_metrics_rules_are_pinned(s: &impl FullStore) {
    let attributed = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("test-model".to_string()),
    };
    let update = |id: letopis_core::ids::ItemId, patch: ItemPatch, reason: &str| ChangeOp::Update {
        id,
        patch,
        reason: reason.to_string(),
    };
    let title_patch = |title: &str| ItemPatch {
        title: Some(title.to_string()),
        ..ItemPatch::default()
    };
    async fn file(
        s: &impl FullStore,
        set: ChangeSet,
        at: &str,
    ) -> Result<letopis_core::change::AppliedRun, letopis_core::error::StoreError> {
        s.apply(set, crate::fixtures::ts(at)).await
    }

    // A: edited on day 8 — outside the 7-day window.
    let a = file(
        s,
        attributed(vec![create(ItemKind::Task, "Fix the welder pump", &[])]),
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap()
    .created(0)
    .unwrap();
    file(
        s,
        attributed(vec![update(
            a,
            title_patch("Fix the welder pump (again)"),
            "the owner corrects it",
        )]),
        "2026-12-16T10:00:00Z",
    )
    .await
    .unwrap();

    // B: a review-answer edit does not count.
    let b = file(
        s,
        attributed(vec![create(ItemKind::Task, "Call the dentist", &[])]),
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap()
    .created(0)
    .unwrap();
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            b,
            title_patch("Call the dentist at noon"),
            "review answer: answered on a card",
        )],
        "2026-12-09T10:00:00Z",
    )
    .await;

    // C: a Confirmed item's edits do not count. The confirm itself carries the
    // review-answer reason (as the evening review's Done does), so it is not an
    // edit either; the later title edit sees a Confirmed before-image.
    let c = file(
        s,
        attributed(vec![create(ItemKind::Task, "Water the plants", &[])]),
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap()
    .created(0)
    .unwrap();
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: c,
            patch: ItemPatch {
                provenance: Some(Provenance::Confirmed),
                ..ItemPatch::default()
            },
            reason: "review answer: answered Done on an evening review card".to_string(),
        }],
        "2026-12-09T10:00:00Z",
    )
    .await;
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            c,
            title_patch("Water the plants tonight"),
            "the owner corrects it",
        )],
        "2026-12-10T10:00:00Z",
    )
    .await;

    // D: a user-run remove counts as undone.
    let d = file(
        s,
        attributed(vec![create(ItemKind::Task, "Book the train", &[])]),
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap()
    .created(0)
    .unwrap();
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Remove {
            id: d,
            reason: "never mind".to_string(),
        }],
        "2026-12-09T10:00:00Z",
    )
    .await;

    // E: an undone edit row does not count.
    let e = file(
        s,
        attributed(vec![create(ItemKind::Task, "Renew the passport", &[])]),
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap()
    .created(0)
    .unwrap();
    let edit = file(
        s,
        attributed(vec![update(
            e,
            title_patch("Renew the passport online"),
            "the owner corrects it",
        )]),
        "2026-12-09T10:00:00Z",
    )
    .await
    .unwrap();
    s.undo(
        UndoTarget::Run(edit.run),
        crate::fixtures::ts("2026-12-09T11:00:00Z"),
    )
    .await
    .unwrap();

    // F: a create before `since` does not count.
    file(
        s,
        attributed(vec![create(ItemKind::Task, "An older item", &[])]),
        "2026-11-25T10:00:00Z",
    )
    .await
    .unwrap();

    // G: a check-role run forms its own group.
    file(
        s,
        ChangeSet {
            run: RunKind::Check,
            capture: None,
            ops: vec![create(ItemKind::Task, "A checked item", &[])],
            role: Some("check".to_string()),
            model: Some("check-model".to_string()),
        },
        "2026-12-08T10:00:00Z",
    )
    .await
    .unwrap();

    let metrics = s
        .correction_metrics(ts("2026-12-01T00:00:00Z"))
        .await
        .unwrap();
    assert_eq!(metrics.len(), 2, "the check group and the filing group");
    // Ordered by week, then role, then model: check first.
    assert_eq!(metrics[0].role, "check");
    assert_eq!(metrics[0].model, "check-model");
    assert_eq!(metrics[0].week.to_string(), "2026-12-07");
    assert_eq!(metrics[0].created, 1);
    assert_eq!(metrics[0].edited, 0);
    assert_eq!(metrics[0].undone, 0);
    assert_eq!(metrics[1].role, "quick_pass");
    assert_eq!(metrics[1].model, "test-model");
    assert_eq!(
        metrics[1].created, 5,
        "A–E count; F is before the cutoff, G is its own group"
    );
    assert_eq!(
        metrics[1].edited, 0,
        "day 8, review answer, Confirmed and undone edits all excluded"
    );
    assert_eq!(metrics[1].undone, 1, "the user-run remove");
}
