//! The app outbox's concurrency against PostgreSQL: `seq` order is commit order, so a poller
//! that remembers the highest `seq` it saw never skips a row that commits late. Needs
//! LETOPIS_TEST_DATABASE_URL (see AGENTS.md); without it the tests print "skipped" and pass.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the other store tests)"
)]

use letopis_core::chat::ChannelRef;
use letopis_core::ports::{AppDirection, AppOutbox, NewAppMessage};
use letopis_store::PgStore;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// The lock every write takes first (migration 0036): one conversation, one order.
const APP_CHAT_LOCK: &str = "SELECT pg_advisory_xact_lock(7240001)";

/// The channel the user's chat page reads.
const CHANNEL: &str = "app:owner";

/// When the rows were written.
fn at() -> jiff::Timestamp {
    "2026-12-08T10:00:00Z".parse().expect("a timestamp")
}

/// One out message on the user's channel.
fn message(text: &str) -> NewAppMessage {
    NewAppMessage {
        channel: ChannelRef(CHANNEL.to_string()),
        direction: AppDirection::Out,
        text: text.to_string(),
        buttons: Vec::new(),
        lines: Vec::new(),
        images: Vec::new(),
        reply_to: None,
    }
}

/// Holds the outbox's lock in a hand transaction, runs `write` and waits: the write takes the
/// same lock, so it must still be running when the wait runs out, and the reader's `app_max_seq`
/// must not have moved while it waits. Returns the write's result and that `app_max_seq`.
async fn held_until_the_lock_is_free<F>(
    store: &Arc<PgStore>,
    write: impl FnOnce(Arc<PgStore>) -> F,
) -> (F::Output, i64)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let before = store.app_max_seq(CHANNEL).await.unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    sqlx::query(APP_CHAT_LOCK).execute(&mut *tx).await.unwrap();
    let mut task = tokio::spawn(write(Arc::clone(store)));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut task)
            .await
            .is_err(),
        "the write ran without taking the outbox's lock"
    );
    assert_eq!(
        store.app_max_seq(CHANNEL).await.unwrap(),
        before,
        "the reader sees the same seq while the write waits"
    );
    tx.commit().await.unwrap();
    (task.await.unwrap(), before)
}

/// Twenty writes at once get 20 rows whose `seq` — and `id`, in `seq` order — only grow.
#[tokio::test]
async fn concurrent_writes_get_distinct_ordered_seqs() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let store = Arc::new(store);
    let mut tasks = Vec::new();
    for i in 0..20 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .add_app_message(message(&format!("m{i}")), at())
                .await
                .unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let rows = store.app_messages_after(CHANNEL, 0, 500).await.unwrap();
    assert_eq!(rows.len(), 20, "every write landed");
    for pair in rows.windows(2) {
        assert!(pair[1].seq > pair[0].seq, "the seqs only grow");
        assert!(
            pair[1].id > pair[0].id,
            "the ids follow the seqs, so id order is commit order"
        );
    }
    let mut texts: Vec<String> = rows.iter().map(|row| row.text.clone()).collect();
    texts.sort();
    let mut expected: Vec<String> = (0..20).map(|i| format!("m{i}")).collect();
    expected.sort();
    assert_eq!(texts, expected, "every write landed once");
}

/// Two sends at once with one key store one: every send gets the row the
/// first one filed back, and only the first filed it.
#[tokio::test]
async fn two_sends_at_once_with_one_key_store_one() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let store = Arc::new(store);
    let key = "22222222-2222-4222-8222-222222222222";
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .add_app_message_keyed(message("the same words"), Some(key), at())
                .await
                .unwrap()
        }));
    }
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }
    let filed: Vec<i64> = results
        .iter()
        .filter(|(_, was_known)| !*was_known)
        .map(|(row, _)| row.id)
        .collect();
    assert_eq!(filed.len(), 1, "exactly one send filed the row");
    for (row, _) in &results {
        assert_eq!(
            row.id, filed[0],
            "every send gets the row the first one filed"
        );
    }
    let rows = store.app_messages_after(CHANNEL, 0, 500).await.unwrap();
    assert_eq!(rows.len(), 1, "the channel holds one row");
    assert_eq!(rows[0].text, "the same words");
}

/// A message that waits for the lock commits after the reader's `app_max_seq`.
#[tokio::test]
async fn a_reader_never_skips_a_late_commit() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let store = Arc::new(store);
    let (added, before) = held_until_the_lock_is_free(&store, |store| async move {
        store.add_app_message(message("late"), at()).await.unwrap()
    })
    .await;
    assert!(
        added.seq > before,
        "the late commit took a seq after the one the reader saw: {} > {}",
        added.seq,
        before
    );
}

/// An edit of a row written before the hand transaction waits for the lock too.
#[tokio::test]
async fn an_edit_waits_for_the_lock_too() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let store = Arc::new(store);
    let row = store.add_app_message(message("first"), at()).await.unwrap();
    let (_, before) = held_until_the_lock_is_free(&store, {
        let id = row.id;
        move |store| async move {
            store
                .edit_app_message(id, Some("edited"), &[], at())
                .await
                .unwrap()
        }
    })
    .await;
    let edited = store.app_message(row.id).await.unwrap().expect("the row");
    assert!(
        edited.seq > before,
        "the late edit took a seq after the one the reader saw: {} > {}",
        edited.seq,
        before
    );
    assert_eq!(edited.text, "edited");
}

/// A reaction on a row written before the hand transaction waits for the lock too.
#[tokio::test]
async fn a_reaction_waits_for_the_lock_too() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    let store = Arc::new(store);
    let row = store.add_app_message(message("first"), at()).await.unwrap();
    let (_, before) = held_until_the_lock_is_free(&store, {
        let id = row.id;
        move |store| async move { store.set_app_reaction(id, "✅", true, at()).await.unwrap() }
    })
    .await;
    let reacted = store.app_message(row.id).await.unwrap().expect("the row");
    assert!(
        reacted.seq > before,
        "the late reaction took a seq after the one the reader saw: {} > {}",
        reacted.seq,
        before
    );
    assert_eq!(reacted.reactions, vec!["✅".to_string()]);
}
