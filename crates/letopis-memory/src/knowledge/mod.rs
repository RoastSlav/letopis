//! Applying change sets and undoing them. Split under R7: [`rows`] holds the
//! change-log row writer, [`apply`] the body of the apply itself, step by step.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::change::{AppliedRun, ChangeRecord, ChangeSet, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::PageId;
use letopis_core::ports::KnowledgeWrite;

use super::{MemoryStore, State};

mod apply;
pub(crate) use apply::apply_set;

mod guards;
use guards::refuse_moved_pages;

mod rows;
pub(crate) use rows::push_row;

#[async_trait]
impl KnowledgeWrite for MemoryStore {
    async fn apply(&self, set: ChangeSet, at: Timestamp) -> Result<AppliedRun, StoreError> {
        let mut guard = self.lock();
        let mut state = guard.clone();
        let applied = apply_set(&mut state, set, at)?;
        *guard = state;
        Ok(applied)
    }

    /// Applies only while every listed page is still at the version the caller read:
    /// the whole check runs under the store's lock, so a page that moved between the
    /// read and the write refuses the set and nothing is written.
    async fn apply_if_unchanged(
        &self,
        set: ChangeSet,
        pages: &[(PageId, u32)],
        at: Timestamp,
    ) -> Result<AppliedRun, StoreError> {
        let mut guard = self.lock();
        refuse_moved_pages(&guard, pages)?;
        let mut state = guard.clone();
        let applied = apply_set(&mut state, set, at)?;
        *guard = state;
        Ok(applied)
    }

    async fn undo(
        &self,
        target: UndoTarget,
        at: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        super::undo::undo(self, target, at).await
    }
}

#[cfg(test)]
mod tests {
    use crate::MemoryStore;
    use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
    use letopis_core::change::{
        ChangeOp, ChangeSet, ImportInfo, ItemDraft, ItemPatch, RunKind, UndoTarget,
    };
    use letopis_core::error::StoreError;
    use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
    use letopis_core::ports::{CaptureRepo, ChangeLogRead, ItemRead, KnowledgeWrite};

    /// Parses an RFC 3339 timestamp; panics on bad input (tests only). This is the
    /// testkit's `fixtures::ts`, local to the crate that needs it.
    fn ts(s: &str) -> jiff::Timestamp {
        s.parse()
            .unwrap_or_else(|e| panic!("bad timestamp {s:?}: {e}"))
    }

    fn create_task(title: &str) -> ChangeOp {
        ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "said".into(),
        }
    }

    /// Undoing a remove restores the item's status from before the remove, not `Removed`.
    #[tokio::test]
    async fn undo_of_remove_restores_old_status() {
        let store = MemoryStore::new();
        let created = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![create_task("Call the dentist")],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap();
        let id = created.created(0).unwrap();
        assert_eq!(
            store.item(id).await.unwrap().unwrap().status,
            ItemStatus::Open
        );

        let removed = store
            .apply(
                ChangeSet {
                    run: RunKind::Check,
                    capture: None,
                    ops: vec![ChangeOp::Remove {
                        id,
                        reason: "duplicate".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T11:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(
            store.item(id).await.unwrap().unwrap().status,
            ItemStatus::Removed
        );

        store
            .undo(UndoTarget::Run(removed.run), ts("2026-12-08T12:00:00Z"))
            .await
            .unwrap();
        assert_eq!(
            store.item(id).await.unwrap().unwrap().status,
            ItemStatus::Open,
            "undo of a remove brings the old status back"
        );
    }

    /// A model run (here `Check`) can't remove a `Confirmed` item, and writes nothing.
    #[tokio::test]
    async fn confirmed_item_refuses_remove_from_model_run() {
        let store = MemoryStore::new();
        let created = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![create_task("Renew the passport")],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap();
        let id = created.created(0).unwrap();
        store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id,
                        patch: ItemPatch {
                            provenance: Some(Provenance::Confirmed),
                            ..Default::default()
                        },
                        reason: "user said".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T11:00:00Z"),
            )
            .await
            .unwrap();

        let err = store
            .apply(
                ChangeSet {
                    run: RunKind::Check,
                    capture: None,
                    ops: vec![ChangeOp::Remove {
                        id,
                        reason: "tidy".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T12:00:00Z"),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");

        let item = store.item(id).await.unwrap().unwrap();
        assert_eq!(item.status, ItemStatus::Open, "the item was not removed");
        assert_eq!(item.provenance, Provenance::Confirmed);
        // The refused run wrote nothing: only the filing and the confirm are logged.
        let runs = store.recent_runs(None, 10).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|r| r.kind != RunKind::Check));
    }

    /// A model run cannot carry import times; the set is refused and nothing is
    /// written.
    #[tokio::test]
    async fn a_model_run_cannot_carry_import_info() {
        let store = MemoryStore::new();
        let mut draft = ItemDraft::new(ItemKind::Note, "An old note");
        draft.import = Some(ImportInfo {
            created_at: ts("2023-05-01T08:05:00Z"),
            updated_at: ts("2023-06-01T09:00:00Z"),
            capture: None,
        });
        let err = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "filed".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");
        assert!(
            store.recent_runs(None, 10).await.unwrap().is_empty(),
            "the refused run wrote nothing"
        );
    }

    /// An import run keeps the row's own times and capture link, while the run
    /// itself stays at the import time.
    #[tokio::test]
    async fn an_import_run_keeps_the_original_times_and_capture() {
        let store = MemoryStore::new();
        let import_at = ts("2026-12-08T10:00:00Z");
        let capture = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Import,
                    kind: CaptureKind::Text,
                    raw_text: "the old note".into(),
                    files: Vec::new(),
                    said_at: ts("2023-05-01T08:00:00Z"),
                    channel: None,
                    imported_from: Some("spike:1".into()),
                    sensitivity: Sensitivity::Normal,
                },
                import_at,
            )
            .await
            .unwrap();
        let mut draft = ItemDraft::new(ItemKind::Note, "The old plan");
        draft.import = Some(ImportInfo {
            created_at: ts("2023-05-01T08:05:00Z"),
            updated_at: ts("2023-06-01T09:00:00Z"),
            capture: Some(capture.id),
        });
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Import,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "imported from old history".into(),
                    }],
                    role: None,
                    model: None,
                },
                import_at,
            )
            .await
            .unwrap();
        let id = applied.created(0).unwrap();
        let item = store.item(id).await.unwrap().unwrap();
        assert_eq!(item.created_at, ts("2023-05-01T08:05:00Z"));
        assert_eq!(item.updated_at, ts("2023-06-01T09:00:00Z"));
        assert_eq!(item.captures, vec![capture.id]);
        let run = store.recent_runs(None, 10).await.unwrap().remove(0);
        assert_eq!(run.at, import_at, "the run stays at the import time");
    }

    /// A `waits_for` link is stored and read back from both ends.
    #[tokio::test]
    async fn waits_for_link_round_trips() {
        let store = MemoryStore::new();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![
                        create_task("Finish the monitoring move"),
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Mini PC"),
                            reason: "said".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap();
        let task = applied.created(0).unwrap();
        let note = applied.created(1).unwrap();
        store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![ChangeOp::Link {
                        from: letopis_core::change::ItemRef::Existing(task),
                        to: letopis_core::change::ItemRef::Existing(note),
                        relation: letopis_core::change::Relation::WaitsFor,
                        reason: "the task waits for the mini PC".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T11:00:00Z"),
            )
            .await
            .unwrap();
        let expected = |link: &letopis_core::ports::LinkInfo| {
            link.relation == letopis_core::change::Relation::WaitsFor
                && link.from == task
                && link.to == note
        };
        assert!(
            store.links(task).await.unwrap().iter().any(expected),
            "the source sees the link"
        );
        assert!(
            store.links(note).await.unwrap().iter().any(expected),
            "the target sees the link"
        );
    }

    /// A link from an item to itself is refused.
    #[tokio::test]
    async fn self_links_are_refused() {
        let store = MemoryStore::new();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![create_task("Finish the monitoring move")],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap();
        let task = applied.created(0).unwrap();
        let err = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: None,
                    ops: vec![ChangeOp::Link {
                        from: letopis_core::change::ItemRef::Existing(task),
                        to: letopis_core::change::ItemRef::Existing(task),
                        relation: letopis_core::change::Relation::WaitsFor,
                        reason: "itself".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T11:00:00Z"),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Invalid(_)),
            "a self-link is refused as invalid input: {err:?}"
        );
    }
}
