//! The evidence rule on undo: what the change log says about the captures an item
//! keeps. The rule itself is pure (`letopis_core::change::evidence`); this module reads the
//! history and writes the attachment, inside the undo's transaction.

use letopis_core::{
    change::{ChangeRecord, LeftoverEvidence, evidence_standing, latest_adding_run},
    error::StoreError,
    ids::{CaptureId, ItemId},
};
use sqlx::{PgConnection, PgPool};

use crate::changelog::{CHANGE_COLUMNS, CHANGE_FROM, ChangeRow};
use crate::error::db;

/// Applies the rule for every pair: the item's history decides — attach when a run of the
/// capture is still in effect, detach when none is, leave it when the log has no say.
pub(crate) async fn apply_evidence(
    tx: &mut PgConnection,
    pairs: &[(ItemId, CaptureId)],
) -> Result<(), StoreError> {
    for &(item, capture) in pairs {
        let history = history_of(tx, item).await?;
        match evidence_standing(&history, capture) {
            Some(true) => attach(tx, item, capture).await?,
            Some(false) => detach(tx, item, capture).await?,
            None => {}
        }
    }
    Ok(())
}

/// The leftover evidence links: attached (item, capture) pairs with an
/// undone, non-undo row of that capture — the candidates — kept when the log says
/// every adding run is undone (`Some(false)`); each carries the latest adding run.
/// Sorted by (item, capture), the order the candidates come in.
pub(crate) async fn leftover_evidence(pool: &PgPool) -> Result<Vec<LeftoverEvidence>, StoreError> {
    let sql = "SELECT DISTINCT ic.item_id, ic.capture_id
               FROM item_captures ic
               JOIN change_log cl ON cl.item_id = ic.item_id
               JOIN change_runs r ON r.id = cl.run_id
               WHERE r.capture_id = ic.capture_id
                 AND cl.undone_at IS NOT NULL
                 AND r.kind <> 'undo'
               ORDER BY ic.item_id, ic.capture_id";
    let pairs: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_all(pool)
        .await
        .map_err(db)?;
    let mut conn = pool.acquire().await.map_err(db)?;
    let mut out: Vec<LeftoverEvidence> = Vec::new();
    for (item, capture) in pairs {
        let (item, capture) = (ItemId(item), CaptureId(capture));
        let history = history_of(&mut conn, item).await?;
        if matches!(evidence_standing(&history, capture), Some(false))
            && let Some(run) = latest_adding_run(&history, capture)
        {
            out.push(LeftoverEvidence { item, capture, run });
        }
    }
    Ok(out)
}

/// Every change row of one item, joined with its run for its kind and capture.
pub(crate) async fn history_of(
    tx: &mut PgConnection,
    item: ItemId,
) -> Result<Vec<ChangeRecord>, StoreError> {
    let sql = format!("SELECT {CHANGE_COLUMNS} {CHANGE_FROM} WHERE cl.item_id = $1");
    let rows = sqlx::query_as::<_, ChangeRow>(sqlx::AssertSqlSafe(sql))
        .bind(item.0)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    rows.into_iter().map(ChangeRow::into_record).collect()
}

/// Attaches the capture to the item (once — an item already holding it stays).
pub(crate) async fn attach(
    tx: &mut PgConnection,
    item: ItemId,
    capture: CaptureId,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO item_captures (item_id, capture_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(item.0)
    .bind(capture.0)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// Detaches the capture from the item: the log says no run of it is in effect.
pub(crate) async fn detach(
    tx: &mut PgConnection,
    item: ItemId,
    capture: CaptureId,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM item_captures WHERE item_id = $1 AND capture_id = $2")
        .bind(item.0)
        .bind(capture.0)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::PgStore;
    use letopis_core::change::{ChangeOp, ChangeSet, RunKind, UndoTarget};
    use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
    use letopis_testkit::contract::knowledge::seed_undone_update;
    use letopis_testkit::fixtures::ts;

    /// Plants the leftover an undo before left: the capture attached with no
    /// log row — the shared steps undid the run that added it.
    async fn plant(store: &PgStore, item: ItemId, capture: CaptureId) {
        sqlx::query(
            "INSERT INTO item_captures (item_id, capture_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(item.0)
        .bind(capture.0)
        .execute(&store.pool)
        .await
        .unwrap();
    }

    /// A leftover is dropped and the undo brings it back, Postgres side:
    /// apply detaches and writes the row, the undo attaches again, undoing the undo
    /// detaches, and a further `DropEvidence` writes no row.
    #[tokio::test]
    async fn a_leftover_is_dropped_and_undo_brings_it_back() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, capture, _) = seed_undone_update(&store, "Call the dentist").await;
        plant(&store, item, capture).await;
        let before_item = store.item(item).await.unwrap().unwrap();
        assert!(
            store
                .item(item)
                .await
                .unwrap()
                .unwrap()
                .captures
                .contains(&capture),
            "the planted leftover is attached"
        );
        let drop = ChangeOp::DropEvidence {
            item,
            capture,
            reason: "leftover of an undone run".into(),
        };
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![drop.clone()],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T13:00:00Z"),
            )
            .await
            .unwrap();
        assert!(
            applied.changes.iter().all(|change| change.change.is_some()),
            "the drop writes its row"
        );
        assert!(
            !store
                .item(item)
                .await
                .unwrap()
                .unwrap()
                .captures
                .contains(&capture),
            "the leftover comes off"
        );
        // Nothing else about the item changes: `updated_at` and the
        // sensitivity stay through the drop, its undo and its redo.
        let now = store.item(item).await.unwrap().unwrap();
        assert_eq!(
            now.updated_at, before_item.updated_at,
            "the drop leaves updated_at"
        );
        assert_eq!(
            now.sensitivity, before_item.sensitivity,
            "the drop leaves sensitivity"
        );
        store
            .undo(UndoTarget::Run(applied.run), ts("2026-12-08T14:00:00Z"))
            .await
            .unwrap();
        assert!(
            store
                .item(item)
                .await
                .unwrap()
                .unwrap()
                .captures
                .contains(&capture),
            "the undo brings it back"
        );
        let now = store.item(item).await.unwrap().unwrap();
        assert_eq!(
            now.updated_at, before_item.updated_at,
            "the undo leaves updated_at"
        );
        assert_eq!(
            now.sensitivity, before_item.sensitivity,
            "the undo leaves sensitivity"
        );
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let undo_row = store.run_changes(undo_run).await.unwrap().remove(0).id;
        store
            .undo(UndoTarget::Change(undo_row), ts("2026-12-08T15:00:00Z"))
            .await
            .unwrap();
        assert!(
            !store
                .item(item)
                .await
                .unwrap()
                .unwrap()
                .captures
                .contains(&capture),
            "undoing the undo detaches it again"
        );
        let now = store.item(item).await.unwrap().unwrap();
        assert_eq!(
            now.updated_at, before_item.updated_at,
            "the redo leaves updated_at"
        );
        assert_eq!(
            now.sensitivity, before_item.sensitivity,
            "the redo leaves sensitivity"
        );
        let again = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![drop],
                    role: None,
                    model: None,
                },
                ts("2026-12-08T16:00:00Z"),
            )
            .await
            .unwrap();
        assert!(
            again.changes.iter().all(|change| change.change.is_none()),
            "nothing left to drop"
        );
    }

    /// The leftover listing, Postgres side: one planted leftover lists, and a
    /// pair two runs added with only one of them undone does not — the standing run
    /// keeps it.
    #[tokio::test]
    async fn leftover_evidence_lists_only_what_no_standing_run_added() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, capture, run) = seed_undone_update(&store, "Call the dentist").await;
        plant(&store, item, capture).await;
        letopis_testkit::contract::knowledge::seed_half_undone_pair(&store, "Adjust the antenna")
            .await;
        let found = store.leftover_evidence().await.unwrap();
        assert_eq!(
            found.len(),
            1,
            "only the planted leftover lists, the standing pair does not: {found:?}"
        );
        assert_eq!(found[0].item, item);
        assert_eq!(found[0].capture, capture);
        assert_eq!(found[0].run, run, "the latest adding run");
    }

    /// The redo of the repair, Postgres side: the original run is
    /// redone, the evidence stands again, and undoing the repair's undo keeps it
    /// attached.
    #[tokio::test]
    async fn undo_of_the_repair_keeps_a_redone_source() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, capture, _) = seed_undone_update(&store, "Call the dentist").await;
        plant(&store, item, capture).await;
        letopis_testkit::contract::knowledge::undo_of_the_repair_keeps_a_standing_source(
            &store, item, capture, true,
        )
        .await;
    }

    /// … the other way: a new run updates the item from the same capture, the evidence
    /// stands again, and undoing the repair's undo keeps it attached.
    #[tokio::test]
    async fn undo_of_the_repair_keeps_a_new_run_source() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let (item, capture, _) = seed_undone_update(&store, "Call the dentist").await;
        plant(&store, item, capture).await;
        letopis_testkit::contract::knowledge::undo_of_the_repair_keeps_a_standing_source(
            &store, item, capture, false,
        )
        .await;
    }
}
