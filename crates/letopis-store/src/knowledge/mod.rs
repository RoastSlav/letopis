//! Applying change sets: everything in one transaction, every operation logged with the
//! item's before-image, so a failed set writes nothing and every set can be undone.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    change::{AppliedRun, ChangeOp, ChangeRecord, ChangeSet, UndoTarget},
    error::StoreError,
    ids::{ChangeId, CollectionId, ItemId, PageId, RunId},
    item::Item,
    ports::KnowledgeWrite,
};
use sqlx::PgConnection;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::to_db;

mod apply;
mod draft;

pub(crate) use apply::apply_set;

/// Appends one change-log row and returns its id. `before` is the item as it was before the
/// operation (`None` for a create and a link); `collection` names the collection a collection
/// op touched.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(crate) async fn insert_log_row(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    item: Option<ItemId>,
    collection: Option<CollectionId>,
    op: &ChangeOp,
    before: Option<&Item>,
    at: Timestamp,
) -> Result<ChangeId, StoreError> {
    let before = match before {
        Some(item) => Some(serde_json::to_value(item).map_err(backend)?),
        None => None,
    };
    insert_json_log_row(conn, run, op_index, item, collection, op, before, at).await
}

/// A log row whose before-image is already JSON: the user marker's row
/// carries the previous kv value, not an item.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(crate) async fn insert_json_log_row(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    item: Option<ItemId>,
    collection: Option<CollectionId>,
    op: &ChangeOp,
    before: Option<serde_json::Value>,
    at: Timestamp,
) -> Result<ChangeId, StoreError> {
    let id = ChangeId::new();
    sqlx::query(
        "INSERT INTO change_log (id, run_id, op_index, item_id, collection_id, op, before, at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id.0)
    .bind(run.0)
    .bind(i32::try_from(op_index).map_err(|_| backend("a change set cannot have that many ops"))?)
    .bind(item.map(|i| i.0))
    .bind(collection.map(|c| c.0))
    .bind(serde_json::to_value(op).map_err(backend)?)
    .bind(before)
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(id)
}

#[async_trait]
impl KnowledgeWrite for PgStore {
    /// Validates and applies a change set atomically, recording every operation in the change
    /// log with the item's before-image. Nothing is written when any operation fails.
    async fn apply(&self, set: ChangeSet, at: Timestamp) -> Result<AppliedRun, StoreError> {
        // One transaction for the whole set: any error below rolls everything back.
        let mut tx = self.pool.begin().await.map_err(db)?;
        let applied = apply_set(&mut tx, set, at, &[]).await?;
        tx.commit().await.map_err(db)?;
        Ok(applied)
    }

    /// Applies a change set only while every listed page is still at the version the
    /// caller read it at: the apply's own locks take the listed pages with the rest
    /// of the set's pages, in the order capture, items, pages, and refuse a page that
    /// is gone or moved. Nothing is written then. See
    /// [`KnowledgeWrite::apply_if_unchanged`].
    async fn apply_if_unchanged(
        &self,
        set: ChangeSet,
        pages: &[(PageId, u32)],
        at: Timestamp,
    ) -> Result<AppliedRun, StoreError> {
        // One transaction: `apply_set` locks the capture, the items and the pages in
        // the one order every writer takes, and checks the listed versions.
        let mut tx = self.pool.begin().await.map_err(db)?;
        let applied = apply_set(&mut tx, set, at, pages).await?;
        tx.commit().await.map_err(db)?;
        Ok(applied)
    }

    /// Undoes a change or a whole run: the before-images come back, created items are removed
    /// again, links the run added are dropped. See [`crate::undo`].
    async fn undo(
        &self,
        target: UndoTarget,
        at: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        crate::undo::undo(&self.pool, target, at).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
    use letopis_core::change::{ImportInfo, ItemDraft, RunKind};
    use letopis_core::item::ItemKind;
    use letopis_core::ports::{CaptureRepo, ChangeLogRead, ItemRead};

    fn import_info() -> ImportInfo {
        ImportInfo {
            created_at: "2023-05-01T08:05:00Z".parse().unwrap(),
            updated_at: "2023-06-01T09:00:00Z".parse().unwrap(),
            capture: None,
        }
    }

    /// A model run cannot carry import times; the set is refused and nothing is
    /// written.
    #[tokio::test]
    async fn a_model_run_cannot_carry_import_info() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let mut draft = ItemDraft::new(ItemKind::Note, "An old note");
        draft.import = Some(import_info());
        let set = ChangeSet {
            run: RunKind::Filing,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "filed".into(),
            }],
            role: None,
            model: None,
        };
        let err = store
            .apply(set, "2026-12-08T10:00:00Z".parse().unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");
        assert!(
            store.recent_runs(None, 10).await.unwrap().is_empty(),
            "the refused run wrote nothing"
        );
    }

    /// An import run keeps the row's own times and capture link, while the run and
    /// its change log stay at the import time.
    #[tokio::test]
    async fn an_import_run_keeps_the_original_times_and_capture() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let import_at = "2026-12-08T10:00:00Z".parse().unwrap();
        let capture = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Import,
                    kind: CaptureKind::Text,
                    raw_text: "the old note".into(),
                    files: Vec::new(),
                    said_at: "2023-05-01T08:00:00Z".parse().unwrap(),
                    channel: None,
                    imported_from: Some("spike:1".into()),
                    sensitivity: letopis_core::item::Sensitivity::Normal,
                },
                import_at,
            )
            .await
            .unwrap();
        let mut draft = ItemDraft::new(ItemKind::Note, "The old plan");
        let mut info = import_info();
        info.capture = Some(capture.id);
        draft.import = Some(info);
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
        assert_eq!(item.created_at, "2023-05-01T08:05:00Z".parse().unwrap());
        assert_eq!(item.updated_at, "2023-06-01T09:00:00Z".parse().unwrap());
        assert_eq!(item.captures, vec![capture.id]);
        // The run itself is stamped with the import time, not the old.
        let run = store.recent_runs(None, 10).await.unwrap().remove(0);
        assert_eq!(run.at, import_at);
    }
}
