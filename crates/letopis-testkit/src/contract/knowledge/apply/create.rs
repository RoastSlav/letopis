//! Create-family apply tests: a create set whose ops refer to items created earlier in
//! the same set, and the atomicity of a set that fails midway.

use super::super::{one, update};
use crate::contract::{FullStore, T0, T1};
use crate::fixtures::{create, text_capture, topic, ts};
use letopis_core::change::{
    ChangeOp, ChangeSet, ImportInfo, ItemDraft, ItemPatch, ItemRef, RunKind,
};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Provenance};
use letopis_core::ports::ItemQuery;

/// Creates can refer to items created earlier in the same set, and keep their capture.
/// An anchor's time of day rides with its date through the store.
pub async fn create_with_new_refs(s: &impl FullStore) {
    let cap = s
        .save_capture(text_capture("car stuff", ts(T0)), ts(T0))
        .await
        .unwrap();
    let mut task = ItemDraft::new(ItemKind::Task, "Fix the welder pump");
    task.project = Some(ItemRef::New(0));
    task.topics = vec![topic("car")];
    task.due = Some("2026-12-09".parse().unwrap());
    task.due_time = Some("10:00".parse().unwrap());
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: Some(cap.id),
        ops: vec![
            create(ItemKind::Project, "The car", &["car"]),
            ChangeOp::Create {
                draft: task,
                reason: "said".into(),
            },
        ],
        role: None,
        model: None,
    };
    let run = s.apply(set, ts(T0)).await.unwrap();
    assert_eq!(run.changes.len(), 2);
    let project = run.created(0).unwrap();
    let task = s.item(run.created(1).unwrap()).await.unwrap().unwrap();
    assert_eq!(task.project, Some(project));
    assert_eq!(task.status, ItemStatus::Open, "default status for the kind");
    assert_eq!(task.topics, vec![topic("car")]);
    assert_eq!(task.due, Some("2026-12-09".parse().unwrap()));
    assert_eq!(
        task.due_time,
        Some("10:00".parse().unwrap()),
        "the time of day round-trips with its date"
    );
    assert_eq!(task.captures, vec![cap.id]);
    assert_eq!(task.created_at, ts(T0));
    assert_eq!(task.updated_at, ts(T0));
    assert_eq!(task.provenance, Provenance::Extracted);
}

/// When any operation fails, nothing is written.
pub async fn invalid_set_writes_nothing(s: &impl FullStore) {
    let bad_update = update(
        ItemId::new(),
        ItemPatch {
            title: Some("x".into()),
            ..Default::default()
        },
    );
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![create(ItemKind::Note, "Kept?", &[]), bad_update],
        role: None,
        model: None,
    };
    let err = s.apply(set, ts(T0)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::NotFound(_)),
        "unknown item: {err:?}"
    );
    let all = s
        .list_items(&ItemQuery {
            include_closed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        all.is_empty(),
        "the create before the failing op was rolled back"
    );
    assert!(s.recent_runs(None, 10).await.unwrap().is_empty());

    // Domain rules are checked too (a task can't be "achieved").
    let id = one(s, ItemKind::Task, "Call the dentist", &[]).await;
    let bad = update(
        id,
        ItemPatch {
            status: Some(ItemStatus::Achieved),
            ..Default::default()
        },
    );
    let err = s
        .apply(
            ChangeSet {
                run: RunKind::Tidy,
                capture: None,
                ops: vec![bad],
                role: None,
                model: None,
            },
            ts(T1),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Invalid(_)),
        "invalid status: {err:?}"
    );
}

/// A dormant import keeps the source's time: `dormant_since` is the
/// imported row's own `updated_at` — not the apply time and not the import's
/// `created_at`, which are all different here; the import's nanosecond times read
/// back truncated in both stores.
pub async fn a_dormant_import_keeps_the_source_time(s: &impl FullStore) {
    let mut draft = ItemDraft::new(ItemKind::Note, "An old note");
    draft.dormant = true;
    draft.origin = letopis_core::item::Origin::Imported;
    draft.import = Some(ImportInfo {
        created_at: ts("2023-05-01T08:05:00.123456789Z"),
        updated_at: ts("2023-06-01T09:00:00.987654321Z"),
        capture: None,
    });
    let applied = s
        .apply(
            ChangeSet {
                run: RunKind::Import,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "imported".into(),
                }],
                role: None,
                model: None,
            },
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let id = applied.created(0).expect("created");
    let item = s.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.created_at,
        ts("2023-05-01T08:05:00.123456Z"),
        "the import's created_at rides, truncated"
    );
    assert_eq!(
        item.updated_at,
        ts("2023-06-01T09:00:00.987654Z"),
        "the import's updated_at rides, truncated"
    );
    assert_eq!(
        item.dormant_since,
        Some(ts("2023-06-01T09:00:00.987654Z")),
        "the marker is the import's updated_at, truncated"
    );
}
