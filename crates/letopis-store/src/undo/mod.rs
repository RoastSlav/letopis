//! Undoing a change or a whole run: the before-images come back, created items are
//! removed again, links the run added are dropped, and collections the run created (with
//! their memberships) are deleted. The undo is itself a run of kind `Undo`. Undoing an
//! undo re-applies: a created item comes back as it was, a dropped link comes
//! back live, and the rows run oldest first (`redo`).
//!
//! The row model: a change row `r` is reverted by marking `r.undone_at` and every
//! redo row of it; an undo row `u` (which undid `r`) is re-applied by clearing `r.undone_at`
//! and marking `u`; a redo row stands for its root and reverts the root. Every row the undo
//! writes names the row it undid in `undoes_change`, and a change is in effect exactly when
//! its own row's `undone_at` is empty.

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeOp, ChangeRecord, RunKind, UndoTarget, evidence_pairs},
    error::StoreError,
    ids::{CaptureId, ChangeId, CollectionId, ItemId, RunId},
};
use sqlx::{PgConnection, PgPool};
use std::collections::{HashMap, HashSet};

use crate::error::{backend, db};
use crate::time::{from_db, to_db, truncate};

mod arms;
mod fields;
mod filing;
mod locks;
mod page_fields;
mod redo;

/// A change-log row as the undo sees it: the record plus the op index the undo row mirrors.
#[derive(sqlx::FromRow)]
struct TargetRow {
    id: uuid::Uuid,
    run_id: uuid::Uuid,
    kind: String,
    capture_id: Option<uuid::Uuid>,
    op_index: i32,
    item_id: Option<uuid::Uuid>,
    collection_id: Option<uuid::Uuid>,
    page_id: Option<uuid::Uuid>,
    op: serde_json::Value,
    before: Option<serde_json::Value>,
    at: chrono::DateTime<chrono::Utc>,
    undone_at: Option<chrono::DateTime<chrono::Utc>>,
    undoes_change: Option<uuid::Uuid>,
}

impl TargetRow {
    /// The record as it stands in the log: the selected rows have `undone_at` `None` (the
    /// undo only takes them while they are empty); a loaded row carries what the log holds.
    fn into_record(self) -> Result<ChangeRecord, StoreError> {
        Ok(ChangeRecord {
            id: ChangeId(self.id),
            run: RunId(self.run_id),
            run_kind: crate::changelog::run_kind_from_str(&self.kind)?,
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

/// What one selected row resolved to: the row itself, its root change row and the
/// number of `undoes_change` steps between them.
struct Act {
    /// The op index the new row mirrors: the selected row's.
    op_index: i32,
    /// The selected row: the row the undo was aimed at and the row not yet undone.
    sel: ChangeRecord,
    /// The root change row the walk ends at — the row the undo acts for a redo row.
    root: ChangeRecord,
    /// The `undoes_change` steps from the selected row to the root: 0 is a change row, 1 an
    /// undo row, 2 or more a redo row.
    steps: usize,
}

impl Act {
    /// The row the arms act on: the selected row for a change row (0 steps) and an undo row
    /// (1 step, re-applied with what the undo row holds); the root change row for a redo row
    /// (2 or more steps, reverted with its own op and before-image).
    fn arm(&self) -> &ChangeRecord {
        if self.steps <= 1 {
            &self.sel
        } else {
            &self.root
        }
    }

    /// The row the new log row names as undone: the selected row for a change row and an undo
    /// row, the root change row for a redo row.
    fn undoes(&self) -> ChangeId {
        if self.steps <= 1 {
            self.sel.id
        } else {
            self.root.id
        }
    }

    /// Whether the undo acts on this row at all: a redo row stands for its root, and a root
    /// already in effect (`undone_at` set) is skipped.
    fn acts(&self) -> bool {
        self.steps < 2 || self.root.undone_at.is_none()
    }
}

/// Follows `undoes_change` from the selected row to its root change row, loading the rows it
/// names as needed; a row the log does not hold ends the walk and is taken as the root.
async fn resolve_root(
    tx: &mut PgConnection,
    sel: &ChangeRecord,
) -> Result<(ChangeRecord, usize), StoreError> {
    let mut current = sel.clone();
    let mut steps = 0;
    while let Some(next) = current.undoes_change {
        let Some(row) = load_row(tx, next).await? else {
            break;
        };
        current = row;
        steps += 1;
    }
    Ok((current, steps))
}

/// One change-log row by id, as the undo sees it.
async fn load_row(tx: &mut PgConnection, id: ChangeId) -> Result<Option<ChangeRecord>, StoreError> {
    let sql = "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                     cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                     cl.undoes_change
              FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
              WHERE cl.id = $1";
    let row = sqlx::query_as::<_, TargetRow>(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(id.0)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
    row.map(TargetRow::into_record).transpose()
}

/// Marks one row undone at `at`.
async fn mark_undone(tx: &mut PgConnection, id: ChangeId, at: Timestamp) -> Result<(), StoreError> {
    sqlx::query("UPDATE change_log SET undone_at = $1 WHERE id = $2")
        .bind(to_db(at))
        .bind(id.0)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(())
}

/// Marks every redo row of the change row `root` that has none undone at `at`: a redo row is
/// one that names an undo row of `root`.
async fn mark_redo_rows(
    tx: &mut PgConnection,
    root: ChangeId,
    at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE change_log SET undone_at = $1
         WHERE undone_at IS NULL
           AND undoes_change IN (SELECT id FROM change_log WHERE undoes_change = $2)",
    )
    .bind(to_db(at))
    .bind(root.0)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// Clears `undone_at`: the row is back in effect (a re-applied change row).
async fn clear_undone(tx: &mut PgConnection, id: ChangeId) -> Result<(), StoreError> {
    sqlx::query("UPDATE change_log SET undone_at = NULL WHERE id = $1")
        .bind(id.0)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(())
}

/// The rows of one named target — a change or a run — newest first, so a later op is
/// reversed before the earlier one it built on (undoing a create after an update of
/// the same item would resurrect it).
async fn named_rows(
    tx: &mut PgConnection,
    filter: &'static str,
    id: uuid::Uuid,
) -> Result<Vec<TargetRow>, StoreError> {
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                cl.undoes_change
         FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
         WHERE cl.undone_at IS NULL",
    );
    qb.push(filter).push_bind(id);
    qb.push(" ORDER BY cl.op_index DESC, cl.id DESC");
    qb.build_query_as::<TargetRow>()
        .fetch_all(&mut *tx)
        .await
        .map_err(db)
}

/// locks every capture the undo acts for that a `Filing`, `Check` or
/// `Answer` run carries — the same `FOR NO KEY UPDATE` lock `apply_set` takes for
/// those sets, taken before the rows are selected, so an undo and a queued check of
/// one capture cannot interleave. The target's own run can be an `Undo` run (kind
/// `undo`, no capture): its rows point back through `undoes_change` to the change
/// rows they undid or redid, so the walk follows that chain to the root change rows
/// and takes the kind and capture from the root runs. Captures are locked ordered by
/// id. A missing capture row is left to the foreign keys.
async fn lock_captures(tx: &mut PgConnection, target: &UndoTarget) -> Result<(), StoreError> {
    // The change-log rows the undo is aimed at: the one named change, every row of
    // the named run, or every automatic-run row of a filing run's capture.
    let starts: Vec<uuid::Uuid> = match target {
        UndoTarget::Change(id) => vec![id.0],
        UndoTarget::Run(run) => sqlx::query_scalar("SELECT id FROM change_log WHERE run_id = $1")
            .bind(run.0)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?,
        UndoTarget::Filing(run) => {
            let capture: Option<uuid::Uuid> =
                sqlx::query_scalar("SELECT capture_id FROM change_runs WHERE id = $1")
                    .bind(run.0)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db)?
                    .flatten();
            let Some(capture) = capture else {
                return Ok(());
            };
            let kinds: Vec<&str> = RunKind::ALL
                .into_iter()
                .filter(|kind| kind.is_automatic())
                .map(RunKind::as_str)
                .collect();
            sqlx::query_scalar(
                "SELECT cl.id FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
                 WHERE r.capture_id = $1 AND r.kind = ANY($2)",
            )
            .bind(capture)
            .bind(&kinds)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
        }
    };
    if starts.is_empty() {
        return Ok(());
    }
    // Follow `undoes_change` from those rows to the root change rows (the ones with
    // no `undoes_change`), and take the kind and capture from the root runs.
    let roots: Vec<(String, Option<uuid::Uuid>)> = sqlx::query_as(
        "WITH RECURSIVE walk AS (
             SELECT cl.id, cl.run_id, cl.undoes_change
             FROM change_log cl
             WHERE cl.id = ANY($1)
             UNION
             SELECT cl.id, cl.run_id, cl.undoes_change
             FROM change_log cl
             JOIN walk w ON cl.id = w.undoes_change
         )
         SELECT DISTINCT r.kind, r.capture_id
         FROM walk
         JOIN change_runs r ON r.id = walk.run_id
         WHERE walk.undoes_change IS NULL",
    )
    .bind(&starts)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;
    let mut captures: Vec<uuid::Uuid> = Vec::new();
    for (kind, capture) in roots {
        let follows_filing = RunKind::from_name(&kind)
            .is_some_and(|kind| matches!(kind, RunKind::Filing | RunKind::Check | RunKind::Answer));
        if follows_filing && let Some(capture) = capture {
            captures.push(capture);
        }
    }
    captures.sort_unstable();
    captures.dedup();
    for capture in captures {
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
            .bind(capture)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    }
    Ok(())
}

/// Undoes a change, a whole run or a filing with its capture's follow-ups
/// and returns the rows it undid, newest first.
pub(crate) async fn undo(
    pool: &PgPool,
    target: UndoTarget,
    at: Timestamp,
) -> Result<Vec<ChangeRecord>, StoreError> {
    // the undo time is truncated once, so every written time — `updated_at`
    // included — reads back the same as the database would store it.
    let at = truncate(at)?;
    let mut tx = pool.begin().await.map_err(db)?;
    // the capture lock a Check or Answer apply takes, taken before the rows
    // are selected, so the two cannot interleave.
    lock_captures(&mut tx, &target).await?;
    // the lock order — the log rows this undo acts on and the change rows
    // they stand for, then the item rows they touch, each in one ordered
    // statement, repeated until the select holds no row that was not locked. The `undone_at` reads that decide what acts happen only after the
    // locks: a second undo of one run waits here and then finds nothing left.
    let rows = locks::lock_undo_rows(&mut tx, &target).await?;
    // the filing undo gives each source run its own block of `op_index`, so
    // undoing the undo replays the oldest run's rows first, the order that built them.
    let shifts: Vec<i32> = match target {
        UndoTarget::Filing(_) => filing::op_indexes(&rows),
        UndoTarget::Change(_) | UndoTarget::Run(_) => Vec::new(),
    };
    let mut acts: Vec<Act> = Vec::with_capacity(rows.len());
    for (position, row) in rows.into_iter().enumerate() {
        let op_index = shifts.get(position).copied().unwrap_or(row.op_index);
        let sel = row.into_record()?;
        let (root, steps) = resolve_root(&mut tx, &sel).await?;
        acts.push(Act {
            op_index,
            sel,
            root,
            steps,
        });
    }
    // The rows that do not act: a redo row whose root an earlier undo already reverted.
    // Drop them first, then check for empty — an undo with nothing to act on is a
    // Conflict, not an empty undo run.
    acts.retain(Act::acts);
    if acts.is_empty() {
        return Err(StoreError::Conflict("nothing left to undo".into()));
    }
    // a re-applied run runs oldest first; a reverting run, newest first.
    redo::order(&mut acts);
    // the change rows this undo acts on — a later standing change of one of
    // them is not a clash with another row of the same run.
    let acted: HashSet<ChangeId> = acts.iter().map(|act| act.root.id).collect();

    let undo_run = RunId::new();
    sqlx::query(
        "INSERT INTO change_runs (id, kind, capture_id, undoes, at)
         VALUES ($1, 'undo', NULL, $2, $3)",
    )
    .bind(undo_run.0)
    .bind(serde_json::to_value(target).map_err(backend)?)
    .bind(to_db(at))
    .execute(&mut *tx)
    .await
    .map_err(db)?;

    let mut undone: Vec<ChangeRecord> = Vec::with_capacity(acts.len());
    let mut dead: Vec<ItemId> = Vec::new();
    // The change rows reverted or re-applied: the evidence rule asks about each one's
    // capture after every row is restored, logged and marked.
    let mut evidence: Vec<ChangeRecord> = Vec::new();
    // The rows this undo writes: a kept retraction writes none.
    let mut written = 0usize;
    // the created collections' before-images, read before any arm acts — the
    // state the undo found them in, `None` when already gone. A later row of this undo
    // may drop a membership first, so the read cannot wait for the row's own turn.
    let mut collection_befores: HashMap<CollectionId, serde_json::Value> = HashMap::new();
    for act in &acts {
        let row = act.arm();
        if let (ChangeOp::CreateCollection { .. }, Some(id)) = (&row.op, row.collection)
            && let Some(image) = crate::collections::before_json(&mut tx, id).await?
        {
            collection_befores.insert(id, image);
        }
    }
    for act in &acts {
        // the row acts in `arms` — the state reads, the arm per op and the
        // new row's before-image live there. A retraction row whose page was
        // refreshed keeps the newer page: the row is marked undone alone, no undo
        // row is written for it and it stays out of the returned records.
        let before_json = match arms::act(&mut tx, act, at, &acted, &collection_befores).await? {
            arms::ArmOutcome::Kept => {
                mark_undone(&mut tx, act.root.id, at).await?;
                mark_redo_rows(&mut tx, act.root.id, at).await?;
                continue;
            }
            arms::ArmOutcome::KeptSel => {
                // A re-applied page row kept the newer page: the undo row is
                // marked undone alone; the change row it undid stays marked — its undo
                // effect stands.
                mark_undone(&mut tx, act.sel.id, at).await?;
                continue;
            }
            arms::ArmOutcome::Acted(before) => before,
        };
        // The new row takes its place, item, collection, page and op from the selected row
        // (not the root) and names the row it undid.
        let undo_id = ChangeId::new();
        sqlx::query(
            "INSERT INTO change_log (id, run_id, op_index, item_id, collection_id, page_id, \
             op, before, at, undoes_change) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(undo_id.0)
        .bind(undo_run.0)
        .bind(act.op_index)
        .bind(act.sel.item.map(|i| i.0))
        .bind(act.sel.collection.map(|c| c.0))
        .bind(act.sel.page.map(|p| p.0))
        .bind(serde_json::to_value(&act.sel.op).map_err(backend)?)
        .bind(before_json)
        .bind(to_db(at))
        .bind(act.undoes().0)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        written += 1;
        // Mark: a change row and a redo row revert their root and every redo row of it;
        // an undo row is undone and the change row it reverted is back in effect.
        if act.steps == 1 {
            mark_undone(&mut tx, act.sel.id, at).await?;
            clear_undone(&mut tx, act.root.id).await?;
        } else {
            mark_undone(&mut tx, act.root.id, at).await?;
            mark_redo_rows(&mut tx, act.root.id, at).await?;
        }
        // The record the undo returns: the reverted change row (0 and 2+ steps), the undone
        // undo row (1 step).
        let row = act.arm();
        let mut record = if act.steps <= 1 {
            act.sel.clone()
        } else {
            act.root.clone()
        };
        record.undone_at = Some(truncate(at)?);
        undone.push(record);
        evidence.push(act.root.clone());
        // retraction takes only the `Create` rows this undo reverts —
        // a re-applied create brings its item back, and the page blocks its
        // mirrored page rows restore stay.
        if act.steps != 1
            && matches!(row.op, ChangeOp::Create { .. })
            && let Some(item) = row.item
        {
            dead.push(item);
        }
    }
    // an undo whose every row was a kept retraction writes nothing —
    // the answer is `Changed`, not an empty undo run. When other rows act as well,
    // the run stands.
    if written == 0 {
        return Err(StoreError::changed("the undo would change nothing"));
    }
    // The evidence rule: for every change row the undo reverted or re-applied, the log
    // decides whether the capture it added stays attached to the item.
    crate::evidence::apply_evidence(&mut tx, &evidence_pairs(&evidence)).await?;
    // Retraction on undo: the items this undo just removed —
    // the undo of a create — take the blocks citing them with them, no model call. The
    // edits are logged as rows of this undo run, after the rows it mirrors (so undoing
    // the undo retracts last), and undoing the undo restores them.
    dead.sort_unstable();
    dead.dedup();
    if !dead.is_empty() {
        let dead: HashSet<ItemId> = dead.into_iter().collect();
        let base = acts.iter().map(|act| act.op_index).max().unwrap_or(0) + 1;
        let base = usize::try_from(base).map_err(|_| backend("the undo run has too many rows"))?;
        crate::pages::retract_pages(&mut tx, undo_run, base, &dead, at, &mut Vec::new()).await?;
    }
    tx.commit().await.map_err(db)?;
    Ok(undone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locks::lockwait::assert_a_lock_waiter;
    use crate::pool::PgStore;
    use jiff::civil::Date;
    use letopis_core::change::{ChangeSet, ItemDraft, ItemPatch, RunKind};
    use letopis_core::item::{ItemKind, Sensitivity};
    use letopis_core::ports::{CaptureRepo, ChangeLogRead, ItemRead, KnowledgeWrite};
    use sqlx::Acquire;

    /// Undo of a cleared field round-trips — the before-image restores
    /// the value, and the undo run's log row (the original op, new format) reads the
    /// clear back as a clear, not as "unchanged".
    #[tokio::test]
    async fn undo_of_a_cleared_field_round_trips() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let t0 = "2026-12-08T10:00:00Z".parse().unwrap();
        let due = Date::new(2026, 12, 9).unwrap();
        // An item with a due date, as a user run.
        let draft = ItemDraft {
            due: Some(due),
            ..ItemDraft::new(ItemKind::Task, "Pay the invoice")
        };
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                t0,
            )
            .await
            .unwrap();
        let item = applied.created(0).expect("created");

        // Clear the due.
        let cleared = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id: item,
                        patch: ItemPatch {
                            due: Some(None),
                            ..ItemPatch::default()
                        },
                        reason: "clear".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T11:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(store.item(item).await.unwrap().unwrap().due, None);

        // Undo: the before-image restores the due.
        store
            .undo(
                UndoTarget::Run(cleared.run),
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let after = store.item(item).await.unwrap().expect("the item");
        assert_eq!(after.due, Some(due), "undo restored the value");

        // The undo run's log row carries the original op: the clear reads back as a
        // clear (new format, `v`: 2).
        let history = store.item_history(item).await.unwrap();
        let undo_row = history
            .iter()
            .find(|record| record.run_kind == RunKind::Undo)
            .expect("the undo row");
        let ChangeOp::Update { patch, .. } = &undo_row.op else {
            panic!("the undo row is an Update, got {:?}", undo_row.op);
        };
        assert_eq!(patch.due, Some(None), "the clear round-trips as a clear");
    }

    /// An undo with nothing to act on is a Conflict, not an empty undo run: a redo row
    /// whose root an older build left marked (the create row, its undo row and the redo
    /// row — r marked, u marked, v live) is skipped, and no run is written.
    #[tokio::test]
    async fn an_undo_with_nothing_to_act_on_is_a_conflict() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // A create run, undone (the create row marked, its undo row live), then redone
        // (the undo row marked, the redo row live).
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Task, "Pay the invoice"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let r = applied.changes[0].change.expect("the create writes a row");
        store
            .undo(
                UndoTarget::Run(applied.run),
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let u = store.run_changes(undo_run).await.unwrap().remove(0).id;
        store
            .undo(
                UndoTarget::Change(u),
                "2026-12-08T13:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let redo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        // What an older build left after redoing a create: the first row marked again.
        sqlx::query("UPDATE change_log SET undone_at = $1 WHERE id = $2")
            .bind(to_db("2026-12-08T12:00:00Z".parse().unwrap()))
            .bind(r.0)
            .execute(&store.pool)
            .await
            .unwrap();
        // Undoing the redo row's run: the redo row stands for its root, the root is
        // already in effect — nothing to act on.
        let err = store
            .undo(
                UndoTarget::Run(redo_run),
                "2026-12-08T14:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
        // No empty undo run was written: the create run, the undo run and the redo run.
        assert_eq!(store.recent_runs(None, 10).await.unwrap().len(), 3);
    }

    /// A redo of a collection undo row from an older version has no
    /// before-image — the collection comes back from the row and the op, with the
    /// create row's time and no members.
    #[tokio::test]
    async fn a_redo_without_a_before_image_restores_the_collection() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let t0 = "2026-12-08T10:00:00Z".parse().unwrap();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: vec![ChangeOp::CreateCollection {
                        name: "Home lab".into(),
                        sensitivity: Sensitivity::Normal,
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                t0,
            )
            .await
            .unwrap();
        let row = store.run_changes(applied.run).await.unwrap().remove(0);
        let collection = row.collection.expect("the create names its collection");
        store
            .undo(
                UndoTarget::Run(applied.run),
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let u = store.run_changes(undo_run).await.unwrap().remove(0).id;
        // A row from an older version: no before-image.
        sqlx::query("UPDATE change_log SET before = NULL WHERE id = $1")
            .bind(u.0)
            .execute(&store.pool)
            .await
            .unwrap();
        store
            .undo(
                UndoTarget::Change(u),
                "2026-12-08T13:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let listed = store.collections().await.unwrap();
        assert_eq!(listed.len(), 1);
        let (restored, count) = &listed[0];
        assert_eq!(restored.id, collection, "the same id");
        assert_eq!(restored.name, "Home lab", "the name from the op");
        assert_eq!(
            restored.sensitivity,
            Sensitivity::Normal,
            "the level from the op"
        );
        assert_eq!(restored.created_at, row.at, "the create row's time");
        assert_eq!(*count, 0, "no members");
    }

    /// Saves a capture and applies a filing run carrying it (one create), returning
    /// the capture id and the filing run's id.
    async fn capture_with_filing(
        store: &PgStore,
        at: &str,
    ) -> (letopis_core::ids::CaptureId, letopis_core::ids::RunId) {
        use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
        let saved = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Cli,
                    kind: CaptureKind::Text,
                    raw_text: "a filing the check watches".into(),
                    files: Vec::new(),
                    said_at: at.parse().unwrap(),
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                at.parse().unwrap(),
            )
            .await
            .unwrap();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(saved.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "A filed note"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                at.parse().unwrap(),
            )
            .await
            .unwrap();
        (saved.id, applied.run)
    }

    /// the capture row is held `FOR NO KEY UPDATE` by one connection,
    /// so a `Check` set's apply for that capture waits on the lock and finishes once
    /// the holder releases it.
    #[tokio::test]
    async fn a_check_apply_waits_on_the_capture_lock() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (capture, _filing) = capture_with_filing(&store, "2026-12-08T10:00:00Z").await;
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
            .bind(capture.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(
                    ChangeSet {
                        run: RunKind::Check,
                        capture: Some(capture),
                        ops: vec![ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "A check note"),
                            reason: "test".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let applied = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            applied.changes.iter().any(|c| c.change.is_some()),
            "the check set applied once the lock was free"
        );
    }

    /// an undo of the filing waits on the capture lock a holder keeps,
    /// and finishes once it is released.
    #[tokio::test]
    async fn an_undo_of_the_filing_waits_on_the_capture_lock() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (capture, filing) = capture_with_filing(&store, "2026-12-08T10:00:00Z").await;
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
            .bind(capture.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Filing(filing),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let undone = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the undo finished after the release")
            .unwrap()
            .unwrap();
        assert_eq!(undone.len(), 1, "the filing's row is undone");
    }

    /// an undo of a redo waits on the capture lock too. The target is
    /// an `Undo` run (kind `undo`, no capture), so the lock walk must follow
    /// `undoes_change` to the root filing run's capture — looking only at
    /// the target's own run would lock nothing.
    #[tokio::test]
    async fn an_undo_of_a_redo_waits_on_the_capture_lock() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (capture, filing) = capture_with_filing(&store, "2026-12-08T10:00:00Z").await;
        // Undo the filing, then redo it, so a redo run stands to undo.
        store
            .undo(
                UndoTarget::Filing(filing),
                "2026-12-08T11:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let u = store.run_changes(undo_run).await.unwrap().remove(0).id;
        store
            .undo(
                UndoTarget::Change(u),
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let redo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
            .bind(capture.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Run(redo_run),
                    "2026-12-08T13:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let undone = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the undo of the redo finished after the release")
            .unwrap()
            .unwrap();
        assert!(!undone.is_empty(), "the undo of the redo acts");
    }

    /// The real race: an undo commits while the check's apply waits on
    /// the capture lock. Once it commits, the apply sees the filing undone and gets
    /// the filing-undone Conflict, writing nothing.
    #[tokio::test]
    async fn the_undo_commits_while_the_check_apply_waits_and_it_gets_the_conflict() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (capture, filing) = capture_with_filing(&store, "2026-12-08T10:00:00Z").await;
        // The holder stands in for the undo: it locks the capture and marks the
        // filing's rows undone, then commits while the check's apply waits.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR NO KEY UPDATE")
            .bind(capture.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE change_log SET undone_at = $1 WHERE run_id = $2")
            .bind(to_db("2026-12-08T11:00:00Z".parse().unwrap()))
            .bind(filing.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(
                    ChangeSet {
                        run: RunKind::Check,
                        capture: Some(capture),
                        ops: vec![ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "A check note"),
                            reason: "test".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T12:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the undo committed")
            .unwrap();
        assert!(
            matches!(result, Err(StoreError::Conflict(_))),
            "the check gets the filing-undone Conflict: {result:?}"
        );
        assert!(
            store
                .recent_runs(Some(RunKind::Check), 5)
                .await
                .unwrap()
                .is_empty(),
            "the refused check wrote nothing"
        );
    }

    /// An undo of a wake whose before-image has no `dormant_since` (the row is
    /// written the way the test writes an old one): the image is older than the
    /// field, so the undo gives the item the image's `updated_at` — not the put-aside
    /// time, not the undo's time.
    #[tokio::test]
    async fn undo_of_a_wake_with_an_old_image_gives_the_images_updated_at() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "Candle kit"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let id = applied.created(0).unwrap();
        // Put aside at 11:00, then touched at 11:30: the wake's image holds
        // `updated_at` 11:30 and `dormant_since` 11:00.
        for (at, patch) in [
            (
                "2026-12-08T11:00:00Z",
                ItemPatch {
                    dormant: Some(true),
                    ..ItemPatch::default()
                },
            ),
            (
                "2026-12-08T11:30:00Z",
                ItemPatch {
                    body: Some("wax and wick".into()),
                    ..ItemPatch::default()
                },
            ),
        ] {
            store
                .apply(
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![ChangeOp::Update {
                            id,
                            patch,
                            reason: "test".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    at.parse().unwrap(),
                )
                .await
                .unwrap();
        }
        let wake_run = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id,
                        patch: ItemPatch {
                            dormant: Some(false),
                            ..ItemPatch::default()
                        },
                        reason: "woke it".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let wake_row = store.run_changes(wake_run.run).await.unwrap().remove(0);
        // What an older build left: the image without the field (way).
        sqlx::query("UPDATE change_log SET before = before - 'dormant_since' WHERE id = $1")
            .bind(wake_row.id.0)
            .execute(&store.pool)
            .await
            .unwrap();
        store
            .undo(
                UndoTarget::Change(wake_row.id),
                "2026-12-08T13:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let item = store.item(id).await.unwrap().unwrap();
        assert!(item.dormant, "the undo puts it back to sleep");
        assert_eq!(
            item.dormant_since,
            Some("2026-12-08T11:30:00Z".parse().unwrap()),
            "the old image gives its updated_at"
        );
    }
}
