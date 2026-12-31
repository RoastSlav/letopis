//! The `answer` run kind (migration 0010) round-trips
//! through PostgreSQL — a `RunKind::Answer` change set applies, reads back as `answer`
//! and undoes. The CHECK constraint is the point: a mistake in migration 0010 fails
//! here in CI, not on the server. Needs LETOPIS_TEST_DATABASE_URL (see AGENTS.md);
//! without it the test prints "skipped" and passes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind, UndoTarget};
use letopis_core::item::ItemKind;
use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
use letopis_store::PgStore;
use letopis_testkit::fixtures::{create, ts};

/// A `RunKind::Answer` change set — the price prefetch's kind —
/// applies, reads back and undoes on PostgreSQL: migration 0010's CHECK constraint
/// must know the kind, and the changelog must spell it back.
#[tokio::test]
async fn an_answer_run_applies_reads_back_and_undoes() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // A note, as the user would file it.
    let note = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![create(ItemKind::Note, "Soldering kit", &[])],
                role: None,
                model: None,
            },
            ts("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    // The engine's price run: the CHECK constraint in migration 0010 must accept the
    // kind.
    let run = store
        .apply(
            ChangeSet {
                run: RunKind::Answer,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: note,
                    patch: ItemPatch {
                        price: Some(Some("21.50 EUR".to_string())),
                        ..ItemPatch::default()
                    },
                    reason: "price found on the item's link while answering".to_string(),
                }],
                role: None,
                model: None,
            },
            ts("2026-12-08T10:05:00Z"),
        )
        .await
        .unwrap();
    // The kind round-trips through the database.
    let runs = store.recent_runs(Some(RunKind::Answer), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one answer run: {runs:?}");
    assert_eq!(runs[0].run, run.run, "the run we applied");
    // The price is on the item.
    let item = store.item(note).await.unwrap().unwrap();
    assert_eq!(item.price.as_deref(), Some("21.50 EUR"));
    // Undoing the run clears the price again.
    store
        .undo(UndoTarget::Run(run.run), ts("2026-12-08T10:10:00Z"))
        .await
        .unwrap();
    let item = store.item(note).await.unwrap().unwrap();
    assert_eq!(item.price, None, "the undo cleared the price");
}
