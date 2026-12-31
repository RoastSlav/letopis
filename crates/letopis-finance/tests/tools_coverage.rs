//! The coverage footer: what every tool answer ends with, and the per-account coverage notes.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use common::{insert_account, insert_sync_state, insert_tx};
use letopis_finance::store::Store;
use letopis_finance::tools::coverage::{
    Footer, Pending, Rows, accounts_with_transactions, note, oldest_last_success,
    stored_tx_currencies, stored_tx_range, sync_notes,
};

/// Two accounts with rows in two currencies and one account without a sync row.
async fn rig() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(
        &store,
        "a1",
        Some("Main"),
        "Main account",
        Some("BG80BGBB..."),
        "BGN",
        Some("PERSONAL"),
        "active",
    )
    .await;
    insert_account(&store, "a2", None, "Savings", None, "BGN", None, "active").await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "-12.30",
        "BGN",
        "booked",
        Some("2026-11-01"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "500.00",
        "BGN",
        "booked",
        Some("2026-12-19"),
        None,
        None,
        None,
        "salary",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t3",
        "a2",
        "-9.99",
        "EUR",
        "booked",
        None,
        None,
        Some("2026-12-05"),
        Some("Landlord"),
        "rent",
        None,
    )
    .await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    (dir, store)
}

#[tokio::test]
async fn the_footer_names_the_accounts_the_actual_range_the_currencies_and_the_oldest_sync() {
    let (_d, store) = rig().await;
    let ids = vec!["a1".to_string(), "a2".to_string()];
    let footer = Footer {
        labels: vec!["Main".into(), "Savings".into()],
        range: stored_tx_range(store.pool(), &ids, Rows::WithPending)
            .await
            .expect("range"),
        pending: Pending::Marked,
        currencies: stored_tx_currencies(store.pool(), &ids, Rows::WithPending)
            .await
            .expect("currencies"),
        data_as_of: oldest_last_success(store.pool(), &ids)
            .await
            .expect("oldest"),
        gaps: vec![],
        transfers: 0,
    };
    assert_eq!(
        footer.range,
        Some(("2026-11-01".into(), "2026-12-19".into()))
    );
    assert_eq!(
        footer.currencies,
        vec!["BGN".to_string(), "EUR".to_string()]
    );
    assert_eq!(footer.data_as_of.as_deref(), Some("2026-12-20T10:00:00Z"));
    assert_eq!(
        footer.text(),
        "accounts: Main, Savings · range: 2026-11-01–2026-12-19 · pending: marked · \
         currencies: BGN, EUR (not converted) · data as of 2026-12-20T10:00:00Z"
    );
}

#[tokio::test]
async fn a_row_counts_under_its_transaction_date_when_it_has_no_booking_date() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    // Only the transaction date: the range still sees the row.
    insert_tx(
        &store,
        "t1",
        "a1",
        "-1.00",
        "BGN",
        "pending",
        None,
        None,
        Some("2026-12-10"),
        None,
        "x",
        None,
    )
    .await;
    let ids = vec!["a1".to_string()];
    assert_eq!(
        stored_tx_range(store.pool(), &ids, Rows::WithPending)
            .await
            .expect("range"),
        Some(("2026-12-10".into(), "2026-12-10".into()))
    );
    drop(dir);
}

#[tokio::test]
async fn the_notes_say_why_there_is_no_date_when_there_is_none() {
    let (_d, store) = rig().await;
    let ids = vec!["a1".to_string(), "a2".to_string()];
    let notes = sync_notes(store.pool(), &ids).await.expect("notes");
    let with_tx = accounts_with_transactions(store.pool(), &ids)
        .await
        .expect("with tx");
    // Synced account with rows: the stored last_success.
    assert_eq!(
        note(notes.get("a1"), with_tx.contains("a1")),
        "2026-12-20T10:00:00Z"
    );
    // No sync_state row at all.
    assert_eq!(
        note(notes.get("a2"), with_tx.contains("a2")),
        "never synced"
    );
    // A sync that never finished.
    insert_account(&store, "a3", None, "Fresh", None, "BGN", None, "active").await;
    insert_sync_state(&store, "a3", None, false, None).await;
    let notes = sync_notes(store.pool(), &["a3".into()])
        .await
        .expect("notes");
    assert_eq!(note(notes.get("a3"), false), "first sync not finished");
    // Synced, backfilled, but nothing stored for the account.
    insert_account(&store, "a4", None, "Empty", None, "BGN", None, "active").await;
    insert_sync_state(
        &store,
        "a4",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    let notes = sync_notes(store.pool(), &["a4".into()])
        .await
        .expect("notes");
    assert_eq!(note(notes.get("a4"), false), "no transactions stored");
}

#[tokio::test]
async fn the_footer_range_ignores_rows_the_listing_hides() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "-1.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    // An `other` row and a superseded row outside the listed dates: hidden from the listings.
    insert_tx(
        &store,
        "t2",
        "a1",
        "-99.00",
        "EUR",
        "other",
        Some("2026-11-01"),
        None,
        None,
        Some("Ghost"),
        "gone",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t3",
        "a1",
        "-7.00",
        "BGN",
        "booked",
        Some("2026-10-01"),
        None,
        None,
        Some("Shop"),
        "old",
        Some("t1"),
    )
    .await;
    let ids = vec!["a1".to_string()];
    assert_eq!(
        stored_tx_range(store.pool(), &ids, Rows::WithPending)
            .await
            .expect("range"),
        Some(("2026-12-10".into(), "2026-12-10".into())),
        "the hidden rows do not widen the range"
    );
    assert_eq!(
        stored_tx_currencies(store.pool(), &ids, Rows::WithPending)
            .await
            .expect("currencies"),
        vec!["BGN".to_string()],
        "the hidden row's currency is not listed"
    );
    drop(dir);
}

#[tokio::test]
async fn an_empty_answer_says_none_and_never_synced() {
    let footer = Footer {
        labels: vec![],
        range: None,
        pending: Pending::Excluded,
        currencies: vec![],
        data_as_of: None,
        gaps: vec![],
        transfers: 0,
    };
    assert_eq!(
        footer.text(),
        "accounts: none · range: none · pending: excluded · currencies: none (not converted) · \
         data as of never synced"
    );
}

#[tokio::test]
async fn the_footer_counts_the_own_transfers_it_excludes() {
    let footer = Footer {
        labels: vec!["Main".into()],
        range: None,
        pending: Pending::Excluded,
        currencies: vec!["BGN".into()],
        data_as_of: None,
        gaps: vec![],
        transfers: 2,
    };
    assert!(
        footer.text().ends_with(" · own transfers excluded (2)"),
        "{}",
        footer.text()
    );
}

#[tokio::test]
async fn many_labels_collapse_to_a_count() {
    // 30 labels of 40 characters: joined with ", " that is 1258 characters, over the cap.
    let labels: Vec<String> = (0..30)
        .map(|i| format!("{}{:04}", "x".repeat(36), i))
        .collect();
    assert!(labels.iter().all(|l| l.chars().count() == 40));
    let footer = Footer {
        labels,
        range: Some(("2026-11-01".into(), "2026-12-01".into())),
        pending: Pending::Marked,
        currencies: vec!["BGN".into()],
        data_as_of: Some("2026-12-20T10:00:00Z".into()),
        gaps: vec![],
        transfers: 0,
    };
    assert_eq!(
        footer.text(),
        "accounts: 30 accounts · range: 2026-11-01–2026-12-01 · pending: marked · \
         currencies: BGN (not converted) · data as of 2026-12-20T10:00:00Z"
    );
}

#[tokio::test]
async fn the_label_cap_counts_characters() {
    // Cyrillic: two bytes per character. 499 + 2 + 499 = exactly 1000 characters:
    // the cap counts characters, so the labels are listed in full.
    let a = "а".repeat(499);
    let b = "б".repeat(499);
    let joined = format!("{a}, {b}");
    assert_eq!(joined.chars().count(), 1000, "exactly 1000 characters");
    let footer = Footer {
        labels: vec![a, b],
        range: None,
        pending: Pending::Marked,
        currencies: vec![],
        data_as_of: None,
        gaps: vec![],
        transfers: 0,
    };
    assert!(
        footer.text().starts_with(&format!("accounts: {joined} ·")),
        "1000 characters are listed in full"
    );
    // 499 + 2 + 500 = 1001 characters: over the cap, collapsed to the count.
    let over = Footer {
        labels: vec!["а".repeat(499), "б".repeat(500)],
        ..footer.clone()
    };
    assert!(
        over.text().starts_with("accounts: 2 accounts ·"),
        "1001 characters collapse to a count"
    );
    assert!(
        !over.text().contains('а') && !over.text().contains('б'),
        "no label text survives the collapse"
    );
}
