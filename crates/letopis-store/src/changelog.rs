//! Reading the change log: [`ChangeLogRead`]. Rows are written by `knowledge.rs` when a change
//! set is applied; this module only reads them back for receipts, `/status` and undo lists.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    change::{ChangeRecord, LeftoverEvidence, RunKind, RunSummary},
    error::{DomainError, StoreError},
    ids::{CaptureId, ChangeId, CollectionId, ItemId, RunId},
    ports::ChangeLogRead,
    quality::CorrectionWeek,
};

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::sql::push_limit;
use crate::time::{from_db, from_db_date, to_db};

/// `RunKind` as the database spells it.
pub(crate) fn run_kind_from_str(s: &str) -> Result<RunKind, StoreError> {
    match s {
        "filing" => Ok(RunKind::Filing),
        "check" => Ok(RunKind::Check),
        "tidy" => Ok(RunKind::Tidy),
        "word_fix" => Ok(RunKind::WordFix),
        "user" => Ok(RunKind::User),
        "answer" => Ok(RunKind::Answer),
        "import" => Ok(RunKind::Import),
        "undo" => Ok(RunKind::Undo),
        "page" => Ok(RunKind::Page),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "run_kind",
            format!("unknown run kind {other:?}"),
        ))),
    }
}

/// A `change_log` row joined with its run, as sqlx reads it.
#[derive(sqlx::FromRow)]
pub(crate) struct ChangeRow {
    id: uuid::Uuid,
    run_id: uuid::Uuid,
    kind: String,
    capture_id: Option<uuid::Uuid>,
    item_id: Option<uuid::Uuid>,
    collection_id: Option<uuid::Uuid>,
    page_id: Option<uuid::Uuid>,
    op: serde_json::Value,
    before: Option<serde_json::Value>,
    at: chrono::DateTime<chrono::Utc>,
    undone_at: Option<chrono::DateTime<chrono::Utc>>,
    undoes_change: Option<uuid::Uuid>,
}

impl ChangeRow {
    /// The domain type.
    pub(crate) fn into_record(self) -> Result<ChangeRecord, StoreError> {
        Ok(ChangeRecord {
            id: ChangeId(self.id),
            run: RunId(self.run_id),
            run_kind: run_kind_from_str(&self.kind)?,
            capture: self.capture_id.map(CaptureId),
            item: self.item_id.map(ItemId),
            collection: self.collection_id.map(CollectionId),
            page: self.page_id.map(letopis_core::ids::PageId),
            op: serde_json::from_value(self.op).map_err(backend)?,
            before: self.before,
            at: from_db(self.at)?,
            undone_at: self.undone_at.map(from_db).transpose()?,
            undoes_change: self.undoes_change.map(ChangeId),
        })
    }
}

/// The columns shared by every change-log read, joined with the run for its kind and capture.
pub(crate) const CHANGE_COLUMNS: &str = "cl.id, cl.run_id, r.kind, r.capture_id, cl.item_id,
        cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at, cl.undoes_change";

pub(crate) const CHANGE_FROM: &str = "FROM change_log cl JOIN change_runs r ON r.id = cl.run_id";

#[async_trait]
impl ChangeLogRead for PgStore {
    /// The changes of one run, in the order they were applied.
    async fn run_changes(&self, run: RunId) -> Result<Vec<ChangeRecord>, StoreError> {
        let sql = format!(
            "SELECT {CHANGE_COLUMNS} {CHANGE_FROM}
             WHERE cl.run_id = $1
             ORDER BY cl.op_index, cl.id"
        );
        let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
            .bind(run.0)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ChangeRow::into_record).collect()
    }

    /// The changes of every run in `runs`, grouped in the order the runs were asked,
    /// inside a run as [`run_changes`](Self::run_changes): one query, `array_position`
    /// over the asked ids keeps the group order. Unknown ids match no row; an empty
    /// input returns nothing without a query.
    async fn runs_changes(&self, runs: &[RunId]) -> Result<Vec<ChangeRecord>, StoreError> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<uuid::Uuid> = runs.iter().map(|run| run.0).collect();
        let sql = format!(
            "SELECT {CHANGE_COLUMNS} {CHANGE_FROM}
             WHERE cl.run_id = ANY($1)
             ORDER BY array_position($1, cl.run_id), cl.op_index, cl.id"
        );
        let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
            .bind(ids)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ChangeRow::into_record).collect()
    }

    /// Recent runs, newest first, optionally of one kind. `changes` counts the run's log rows;
    /// `undone` is true only when it has rows and every one is undone.
    async fn recent_runs(
        &self,
        kind: Option<RunKind>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, StoreError> {
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT r.id, r.kind, r.capture_id, r.at, count(cl.id) AS changes,
                    count(cl.id) > 0 AND bool_and(cl.undone_at IS NOT NULL) AS undone
             FROM change_runs r
             LEFT JOIN change_log cl ON cl.run_id = r.id",
        );
        if let Some(kind) = kind {
            qb.push(" WHERE r.kind = ").push_bind(kind.as_str());
        }
        qb.push(
            " GROUP BY r.id, r.kind, r.capture_id, r.at
               ORDER BY r.at DESC, r.id DESC",
        );
        push_limit(&mut qb, limit);
        let rows = qb
            .build_query_as::<RunRow>()
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(RunRow::into_summary).collect()
    }

    /// Every change to one item, oldest first.
    async fn item_history(&self, item: ItemId) -> Result<Vec<ChangeRecord>, StoreError> {
        let sql = format!(
            "SELECT {CHANGE_COLUMNS} {CHANGE_FROM}
             WHERE cl.item_id = $1
             ORDER BY cl.at, cl.id"
        );
        let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
            .bind(item.0)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ChangeRow::into_record).collect()
    }

    /// The leftover evidence links: attached pairs whose every adding run is
    /// undone — see [`ChangeLogRead::leftover_evidence`] and [`crate::evidence`].
    async fn leftover_evidence(&self) -> Result<Vec<LeftoverEvidence>, StoreError> {
        crate::evidence::leftover_evidence(&self.pool).await
    }

    /// Every change row for any of `items` at or after `since`, oldest first — one
    /// batched read for the nightly page scan.
    async fn item_changes(
        &self,
        items: &[ItemId],
        since: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<uuid::Uuid> = items.iter().map(|item| item.0).collect();
        let sql = format!(
            "SELECT {CHANGE_COLUMNS} {CHANGE_FROM}
             WHERE cl.item_id = ANY($1) AND cl.at >= $2
             ORDER BY cl.at, cl.id"
        );
        let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
            .bind(ids)
            .bind(to_db(since))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ChangeRow::into_record).collect()
    }

    /// Change rows for items that moved out of one of `projects` since `since`: the
    /// not-undone `Update` rows whose before-image names one of the projects and whose
    /// item's current project differs from it — only real moves, so
    /// ordinary edits on a child that is still in the project cannot fill the bounded
    /// read and cut a move off — newest first, at most `limit`. The before-image's
    /// project is the item's project as a string ([`ItemId`] is a transparent UUID);
    /// the caller parses the op and checks the patch set the project field.
    async fn moves_since(
        &self,
        projects: &[ItemId],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        // The 0008 expression index carries the bounded read. EXPLAIN
        // on a 5000-row log:
        //   Limit
        //     ->  Sort (cl.at DESC, cl.id DESC)
        //           ->  Nested Loop
        //                 Join Filter: i.project_id IS DISTINCT FROM (cl.before->>'project')::uuid
        //                 ->  Index Scan using change_log_before_project on change_log cl
        //                       Index Cond: before->>'project' = ANY(...) AND at >= ...
        //                 ->  Index Scan using change_runs_pkey on change_runs r
        //                 ->  (items joined on its primary key)
        let sql = format!(
            "SELECT {CHANGE_COLUMNS}
             FROM change_log cl
             JOIN change_runs r ON r.id = cl.run_id
             JOIN items i ON i.id = cl.item_id
             WHERE cl.op->>'op' = 'update'
               AND cl.undone_at IS NULL
               AND cl.at >= $1
               AND cl.before->>'project' = ANY($2)
               -- Only real moves (round 3 fix 10): the item's current project differs
               -- from the before-image's, so a child still in the project keeps its
               -- ordinary edits out of the bounded read.
               AND i.project_id IS DISTINCT FROM (cl.before->>'project')::uuid
             ORDER BY cl.at DESC, cl.id DESC
             LIMIT $3"
        );
        let wanted: Vec<String> = projects.iter().map(|project| project.to_string()).collect();
        let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
            .bind(to_db(since))
            .bind(&wanted)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ChangeRow::into_record).collect()
    }

    /// Correction metrics: per (role, model, ISO week) of the items the
    /// attributed model runs created at or after `since`, how many were edited and
    /// how many undone or removed within 7 days. See [`ChangeLogRead::correction_metrics`]
    /// for the rules; the memory store mirrors them.
    async fn correction_metrics(
        &self,
        since: Timestamp,
    ) -> Result<Vec<CorrectionWeek>, StoreError> {
        // The 7-day window and the review-answer exclusion are shared with the wake
        // gate's correction count: an owner-driven change to an item a model
        // run filed, while it was still extracted.
        let sql = "
            WITH model_creates AS (
                SELECT cl.item_id,
                       cl.run_id AS create_run,
                       cl.at AS created_at,
                       cl.undone_at AS create_undone_at,
                       r.role,
                       r.model,
                       date_trunc('week', cl.at AT TIME ZONE 'UTC')::date AS week
                FROM change_log cl
                JOIN change_runs r ON r.id = cl.run_id
                WHERE cl.op->>'op' = 'create'
                  AND r.role IS NOT NULL
                  AND r.model IS NOT NULL
                  AND cl.at >= $1
            ),
            flags AS (
                SELECT mc.item_id,
                       bool_or(
                           e.op->>'op' = 'update'
                           AND e.undone_at IS NULL
                           AND e.run_id <> mc.create_run
                           AND e.at >= mc.created_at
                           AND e.at <= mc.created_at + interval '7 days'
                           AND e.before->>'provenance' = 'extracted'
                           AND e.op->>'reason' NOT LIKE 'review answer: %'
                           AND er.kind IN ('filing', 'user')
                       ) AS edited,
                       bool_or(
                           e.op->>'op' = 'remove'
                           AND e.undone_at IS NULL
                           AND e.run_id <> mc.create_run
                           AND e.at >= mc.created_at
                           AND e.at <= mc.created_at + interval '7 days'
                           AND er.kind IN ('filing', 'user')
                       ) AS removed
                FROM model_creates mc
                LEFT JOIN change_log e ON e.item_id = mc.item_id
                LEFT JOIN change_runs er ON er.id = e.run_id
                GROUP BY mc.item_id
            ),
            per_item AS (
                SELECT mc.role,
                       mc.model,
                       mc.week,
                       f.edited,
                       f.removed
                           OR (mc.create_undone_at IS NOT NULL
                               AND mc.create_undone_at <= mc.created_at + interval '7 days')
                           AS undone
                FROM model_creates mc
                JOIN flags f ON f.item_id = mc.item_id
            )
            SELECT role,
                   model,
                   week,
                   count(*)::int AS created,
                   -- The categories are exclusive: an edited-then-removed item
                   -- counts as undone only, never as an edit as well.
                   count(*) FILTER (WHERE edited AND NOT undone)::int AS edited,
                   count(*) FILTER (WHERE undone)::int AS undone
            FROM per_item
            GROUP BY role, model, week
            ORDER BY week, role, model";
        let rows: Vec<WeekRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql.to_string()))
            .bind(to_db(since))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(WeekRow::into_week).collect()
    }
}

/// A `correction_metrics` aggregate row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct WeekRow {
    role: String,
    model: String,
    week: chrono::NaiveDate,
    created: i32,
    edited: i32,
    undone: i32,
}

impl WeekRow {
    /// The domain type.
    fn into_week(self) -> Result<CorrectionWeek, StoreError> {
        Ok(CorrectionWeek {
            role: self.role,
            model: self.model,
            week: from_db_date(self.week)?,
            created: u32::try_from(self.created).map_err(backend)?,
            edited: u32::try_from(self.edited).map_err(backend)?,
            undone: u32::try_from(self.undone).map_err(backend)?,
        })
    }
}

/// A `recent_runs` aggregate row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct RunRow {
    id: uuid::Uuid,
    kind: String,
    capture_id: Option<uuid::Uuid>,
    at: chrono::DateTime<chrono::Utc>,
    changes: i64,
    undone: bool,
}

impl RunRow {
    /// The domain type.
    fn into_summary(self) -> Result<RunSummary, StoreError> {
        Ok(RunSummary {
            run: RunId(self.id),
            kind: run_kind_from_str(&self.kind)?,
            capture: self.capture_id.map(CaptureId),
            changes: usize::try_from(self.changes)
                .map_err(|_| backend(format!("change count {} does not fit", self.changes)))?,
            at: from_db(self.at)?,
            undone: self.undone,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::Date;
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
    use letopis_core::item::{ItemKind, Strength};
    use letopis_core::ports::KnowledgeWrite;
    use serde_json::json;

    /// An intention item (the only kind that may carry a strength), as a user run;
    /// returns its id and the run that created it.
    async fn seed_intention(store: &PgStore, title: &str) -> (ItemId, RunId) {
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Intention, title),
                reason: "test".into(),
            }],
            role: None,
            model: None,
        };
        let applied = store
            .apply(set, "2026-12-08T10:00:00Z".parse().unwrap())
            .await
            .unwrap();
        (applied.created(0).expect("created"), applied.run)
    }

    /// A new-format row round-trips through Postgres — a cleared
    /// double-option field comes back `Some(None)`, a set one `Some(Some(v))`, an
    /// unchanged one `None`.
    #[tokio::test]
    async fn a_new_format_row_round_trips_every_double_option_field() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, _) = seed_intention(&store, "Fix the welder pump").await;
        let due = Date::new(2026, 12, 9).unwrap();
        let patch = ItemPatch {
            url: Some(Some("https://example.com".into())),
            price: Some(None),
            strength: Some(Some(Strength::Planned)),
            due: Some(Some(due)),
            waiting_on: Some(None),
            project: Some(None),
            person: None,
            ..ItemPatch::default()
        };
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: patch.clone(),
                reason: "test".into(),
            }],
            role: None,
            model: None,
        };
        store
            .apply(set, "2026-12-08T11:00:00Z".parse().unwrap())
            .await
            .unwrap();

        let history = store.item_history(item).await.unwrap();
        let update = history
            .iter()
            .find(|record| matches!(record.op, ChangeOp::Update { .. }))
            .expect("the update row");
        let ChangeOp::Update { patch: read, .. } = &update.op else {
            unreachable!("matched above")
        };
        assert_eq!(read, &patch, "the whole patch round-trips");
        assert_eq!(read.price, Some(None), "the clear survives");
        assert_eq!(read.waiting_on, Some(None));
        assert_eq!(read.project, Some(None));
        assert_eq!(read.person, None, "unchanged stays unchanged");
    }

    /// An old-format row (already in the log, no `v` marker) reads the
    /// old way — its `null` double-option fields are unchanged (`None`), not cleared.
    #[tokio::test]
    async fn an_old_format_row_reads_null_as_unchanged() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, run) = seed_intention(&store, "Fix the welder pump").await;
        // The row as the old writer left it: every field present, `null` = unchanged
        // (a clear was lost to `null` at write time). Inserted directly — the store
        // only writes the new format now.
        let op = json!({
            "op": "update",
            "id": item,
            "patch": {
                "kind": null, "title": "Old title", "body": null,
                "url": null, "price": null, "status": null, "strength": null,
                "due": null, "waiting_on": null, "project": null, "person": null,
                "topics": null, "provenance": null, "dormant": null, "sensitivity": null
            },
            "reason": "old row",
        });
        sqlx::query(
            "INSERT INTO change_log (id, run_id, op_index, item_id, op, before, at)
             VALUES ($1, $2, 1, $3, $4, NULL, $5)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(run.0)
        .bind(item.0)
        .bind(op)
        .bind(to_db("2026-12-08T12:00:00Z".parse().unwrap()))
        .execute(&store.pool)
        .await
        .unwrap();

        let history = store.item_history(item).await.unwrap();
        let old = history
            .iter()
            .find(|record| matches!(record.op, ChangeOp::Update { .. }))
            .expect("the old row");
        let ChangeOp::Update { patch, .. } = &old.op else {
            unreachable!("matched above")
        };
        assert_eq!(patch.title.as_deref(), Some("Old title"));
        assert_eq!(patch.url, None, "null reads as unchanged, not cleared");
        assert_eq!(patch.price, None);
        assert_eq!(patch.strength, None);
        assert_eq!(patch.due, None);
        assert_eq!(patch.waiting_on, None);
        assert_eq!(patch.project, None);
        assert_eq!(patch.person, None);
    }
}
