//! Migration 0038's backfill: old undo rows name what they undid, and a change an earlier
//! build really redid reads as in effect again. Needs LETOPIS_TEST_DATABASE_URL; without it
//! the test prints "skipped" and passes.

use crate::pool::PgStore;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::{ChangeId, ItemId, RunId};
use letopis_core::item::ItemKind;
use letopis_core::ports::{ChangeLogRead, KnowledgeWrite};

const MIGRATION: &str = include_str!("../../migrations/0038_change_log_undoes.sql");

/// The migration's two backfill `UPDATE`s, run as they are written (the ALTER and the index
/// are already applied on the fresh database).
async fn run_backfill(store: &PgStore) {
    let body: String = MIGRATION
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for statement in body.split(';') {
        let statement = statement.trim();
        if !statement.starts_with("UPDATE change_log") {
            continue;
        }
        // The statements are the migration's own text, not input: `AssertSqlSafe` copies
        // them so they need not be `'static`.
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&store.pool)
            .await
            .unwrap();
    }
}

/// The row an undo named, as the log holds it: the `undoes_change` it names and whether it
/// is marked undone.
async fn row(store: &PgStore, id: uuid::Uuid) -> (Option<uuid::Uuid>, bool) {
    sqlx::query_as::<_, (Option<uuid::Uuid>, bool)>(
        "SELECT undoes_change, undone_at IS NOT NULL FROM change_log WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&store.pool)
    .await
    .unwrap()
}

/// An item as a user run at `at`.
async fn create_item(store: &PgStore, title: &str, at: &str) -> ItemId {
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Task, title),
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            at.parse().unwrap(),
        )
        .await
        .unwrap();
    applied.created(0).expect("created")
}

/// An old build's undo rows: named by nothing until the migration runs.
async fn name_nothing(store: &PgStore) {
    sqlx::query("UPDATE change_log SET undoes_change = NULL")
        .execute(&store.pool)
        .await
        .unwrap();
}

/// An update run on `id` at `at`; returns the run and its row.
async fn update_run(store: &PgStore, id: ItemId, at: &str) -> (RunId, ChangeId) {
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::Check,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id,
                    patch: ItemPatch {
                        title: Some("touched".into()),
                        ..ItemPatch::default()
                    },
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            at.parse().unwrap(),
        )
        .await
        .unwrap();
    (applied.run, applied.changes[0].change.expect("a row"))
}

/// A create run at `at`; returns the run, its row and the item.
async fn create_run(store: &PgStore, title: &str, at: &str) -> (RunId, ChangeId, ItemId) {
    let applied = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Task, title),
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            at.parse().unwrap(),
        )
        .await
        .unwrap();
    (
        applied.run,
        applied.changes[0].change.expect("a row"),
        applied.created(0).expect("created"),
    )
}

/// The id of the row the newest undo wrote.
async fn newest_undo_row_id(store: &PgStore) -> ChangeId {
    let run = store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    store.run_changes(run).await.unwrap().remove(0).id
}

/// Marks `id` undone at `at` — what an older build left behind.
async fn mark(store: &PgStore, id: ChangeId, at: &str) {
    sqlx::query("UPDATE change_log SET undone_at = $1 WHERE id = $2")
        .bind(crate::time::to_db(at.parse().unwrap()))
        .bind(id.0)
        .execute(&store.pool)
        .await
        .unwrap();
}

/// The newest undo run's rows, oldest op first.
async fn newest_undo_rows(store: &PgStore) -> Vec<(uuid::Uuid, i32)> {
    let run = store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    sqlx::query_as::<_, (uuid::Uuid, i32)>(
        "SELECT id, op_index FROM change_log WHERE run_id = $1 ORDER BY op_index",
    )
    .bind(run.0)
    .fetch_all(&store.pool)
    .await
    .unwrap()
}

mod dormant_backfill;
mod marks;
mod names;
