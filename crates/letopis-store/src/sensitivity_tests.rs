//! The `sensitivity` CHECK after migration 0026: `sensitive` passes, the old `local_only` fails.
//! Needs LETOPIS_TEST_DATABASE_URL; without it the test prints "skipped" and passes.

use letopis_core::change::{ChangeSet, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::KnowledgeWrite;
use letopis_testkit::fixtures::{create, ts};

use crate::pool::PgStore;

#[tokio::test]
async fn the_check_takes_sensitive_and_refuses_the_old_spelling() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let created = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![create(ItemKind::Note, "A note", &[])],
                role: None,
                model: None,
            },
            ts("2026-12-19T10:00:00Z"),
        )
        .await
        .unwrap();
    let id: ItemId = created.created(0).unwrap();

    let old = sqlx::query("UPDATE items SET sensitivity = 'local_only' WHERE id = $1")
        .bind(id.0)
        .execute(&store.pool)
        .await;
    assert!(old.is_err(), "the old spelling no longer passes the CHECK");

    let new = sqlx::query("UPDATE items SET sensitivity = 'sensitive' WHERE id = $1")
        .bind(id.0)
        .execute(&store.pool)
        .await;
    assert!(new.is_ok(), "the new spelling passes: {new:?}");
}
