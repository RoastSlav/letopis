//! Migration 0040's backfill: `dormant_since` gets the `updated_at` of
//! dormant items — what the answer marker shows today — and nothing else moves. Needs
//! LETOPIS_TEST_DATABASE_URL; without it the test prints "skipped" and passes.

use crate::pool::PgStore;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind};
use letopis_core::ports::{ItemRead, KnowledgeWrite};

const MIGRATION: &str = include_str!("../../migrations/0040_item_dormant_since.sql");

/// The migration's own backfill `UPDATE`, taken from the file and not copied.
async fn run_backfill(store: &PgStore) {
    let body: String = MIGRATION
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for statement in body.split(';') {
        let statement = statement.trim();
        if !statement.starts_with("UPDATE items") {
            continue;
        }
        // The statements are the migration's own text, not input: `AssertSqlSafe`
        // copies them so they need not be `'static`.
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&store.pool)
            .await
            .unwrap();
    }
}

/// A note, dormant or not, as a user run at `at`.
async fn create(store: &PgStore, dormant: bool, at: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, "Candle kit");
    draft.dormant = dormant;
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
            at.parse().unwrap(),
        )
        .await
        .unwrap();
    applied.created(0).expect("created")
}

/// The item's body changes at `at`, so its `updated_at` parts from `created_at`.
async fn touch_body(store: &PgStore, id: ItemId, at: &str) {
    store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id,
                    patch: ItemPatch {
                        body: Some("wax and wick".into()),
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
}

/// The backfill fills only dormant items and never touches `updated_at`: an emptied
/// column gets the dormant item's own `updated_at`, the awake item stays empty, and
/// no `updated_at` changed.
#[tokio::test]
async fn the_backfill_fills_only_dormant_items_and_never_touches_updated_at() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // Distinct times, so a wrong source or a missing `WHERE` cannot pass unnoticed.
    // The dormant item's body changes after its creation, so a backfill from
    // `created_at` cannot pass for its `updated_at`.
    let dormant = create(&store, true, "2026-12-08T10:00:00Z").await;
    touch_body(&store, dormant, "2026-12-08T10:30:00Z").await;
    let awake = create(&store, false, "2026-12-08T11:00:00Z").await;
    // As the old database holds them: the column empty.
    sqlx::query("UPDATE items SET dormant_since = NULL")
        .execute(&store.pool)
        .await
        .unwrap();
    let dormant_before: Item = store.item(dormant).await.unwrap().unwrap();
    let awake_before: Item = store.item(awake).await.unwrap().unwrap();
    assert_ne!(
        dormant_before.updated_at, dormant_before.created_at,
        "the body touch parts updated_at from created_at"
    );
    assert_eq!(dormant_before.dormant_since, None, "the column is emptied");

    run_backfill(&store).await;

    let dormant_after = store.item(dormant).await.unwrap().unwrap();
    let awake_after = store.item(awake).await.unwrap().unwrap();
    assert_eq!(
        dormant_after.dormant_since,
        Some(dormant_before.updated_at),
        "the dormant item gets its own updated_at"
    );
    assert_eq!(
        awake_after.dormant_since, None,
        "the awake item gets nothing"
    );
    assert_eq!(
        dormant_after.updated_at, dormant_before.updated_at,
        "no updated_at changed"
    );
    assert_eq!(
        awake_after.updated_at, awake_before.updated_at,
        "no updated_at changed"
    );
}
