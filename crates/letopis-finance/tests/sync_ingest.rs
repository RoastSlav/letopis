//! Ingest and identity: references, fingerprints with occurrences, pending twins, ageing.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use common::{store_with_account, tx};
use jiff::Timestamp;
use letopis_finance::provider::{ProviderTransaction, TxStatus};
use letopis_finance::store::Store;
use letopis_finance::sync::{Counts, Seen, age_out_pending, ingest_page};
use sqlx::Row;

fn at(s: &str) -> Timestamp {
    s.parse().expect("time")
}

async fn ingest(store: &Store, account: &str, page: &[ProviderTransaction], now: &str) -> Counts {
    let mut db = store.begin_write().await.expect("tx");
    let counts = ingest_page(
        &mut db,
        account,
        "run-1",
        page,
        &mut Seen::new(None),
        at(now),
    )
    .await
    .expect("ingest");
    db.commit().await.expect("commit");
    counts
}

async fn count(store: &Store, table: &str) -> i64 {
    sqlx::query(match table {
        "raw_records" => "SELECT COUNT(*) AS n FROM raw_records",
        _ => "SELECT COUNT(*) AS n FROM transactions",
    })
    .fetch_one(store.pool())
    .await
    .expect("count")
    .get("n")
}

fn three() -> Vec<ProviderTransaction> {
    ["a", "b", "c"]
        .iter()
        .map(|r| {
            tx(
                Some(r),
                TxStatus::Booked,
                "2026-12-10",
                "-5.00",
                Some("Shop"),
                r,
            )
        })
        .collect()
}

#[tokio::test]
async fn booked_rows_with_reference_are_inserted_once() {
    let (_d, store, acc) = store_with_account().await;
    let first = ingest(&store, &acc, &three(), "2026-12-20T10:00:00Z").await;
    assert_eq!((first.new, first.updated, first.unchanged), (3, 0, 0));
    assert_eq!(first.new_ids.len(), 3);
    let again = ingest(&store, &acc, &three(), "2026-12-20T16:00:00Z").await;
    assert_eq!((again.new, again.updated, again.unchanged), (0, 0, 3));
    assert!(again.new_ids.is_empty());
    assert_eq!(count(&store, "transactions").await, 3);
    // Raw payloads are stored on insert only, and rows with a reference have no fingerprint.
    assert_eq!(count(&store, "raw_records").await, 3);
    let row = sqlx::query("SELECT fingerprint, occurrence, last_seen FROM transactions LIMIT 1")
        .fetch_one(store.pool())
        .await
        .expect("row");
    assert!(row.get::<Option<String>, _>("fingerprint").is_none());
    assert!(row.get::<Option<i64>, _>("occurrence").is_none());
    assert_eq!(row.get::<String, _>("last_seen"), "2026-12-20T16:00:00Z");
}

#[tokio::test]
async fn a_changed_amount_updates_and_keeps_a_new_raw_payload() {
    let (_d, store, acc) = store_with_account().await;
    ingest(&store, &acc, &three(), "2026-12-20T10:00:00Z").await;
    let mut page = three();
    page[1] = tx(
        Some("b"),
        TxStatus::Booked,
        "2026-12-10",
        "-6.00",
        Some("Shop"),
        "b",
    );
    let c = ingest(&store, &acc, &page, "2026-12-20T16:00:00Z").await;
    assert_eq!((c.new, c.updated, c.unchanged), (0, 1, 2));
    assert_eq!(count(&store, "raw_records").await, 4);
}

#[tokio::test]
async fn identical_rows_without_reference_get_occurrences_and_survive_a_refetch() {
    let (_d, store, acc) = store_with_account().await;
    let one = tx(
        None,
        TxStatus::Booked,
        "2026-12-10",
        "-2.50",
        Some("Cafe  Roma"),
        "Coffee",
    );
    let page = vec![one.clone(), one.clone()];
    let c = ingest(&store, &acc, &page, "2026-12-20T10:00:00Z").await;
    assert_eq!(c.new, 2);
    let occ: Vec<i64> = sqlx::query("SELECT occurrence FROM transactions ORDER BY occurrence")
        .fetch_all(store.pool())
        .await
        .expect("rows")
        .iter()
        .map(|r| r.get("occurrence"))
        .collect();
    assert_eq!(occ, vec![0, 1]);
    // Spacing and case do not change identity.
    let mut same = one.clone();
    same.counterparty = Some("cafe roma".into());
    let c = ingest(&store, &acc, &[same, one], "2026-12-20T16:00:00Z").await;
    assert_eq!((c.new, c.unchanged), (0, 2));
    assert_eq!(count(&store, "transactions").await, 2);
}

#[tokio::test]
async fn a_booked_row_supersedes_its_pending_twin() {
    let (_d, store, acc) = store_with_account().await;
    let pending = tx(
        None,
        TxStatus::Pending,
        "2026-12-10",
        "-12.30",
        Some("Corner Shop"),
        "Card",
    );
    let other = tx(
        None,
        TxStatus::Pending,
        "2026-12-10",
        "-99.00",
        Some("Corner Shop"),
        "Card",
    );
    ingest(&store, &acc, &[pending, other], "2026-12-11T10:00:00Z").await;
    let booked = tx(
        Some("r1"),
        TxStatus::Booked,
        "2026-12-13",
        "-12.30",
        Some("corner shop"),
        "Card",
    );
    let c = ingest(&store, &acc, &[booked], "2026-12-14T10:00:00Z").await;
    let booked_id = c.new_ids[0].clone();
    let rows =
        sqlx::query("SELECT amount, superseded_by FROM transactions WHERE status = 'pending'")
            .fetch_all(store.pool())
            .await
            .expect("rows");
    for r in rows {
        let by: Option<String> = r.get("superseded_by");
        if r.get::<String, _>("amount") == "-12.30" {
            assert_eq!(by.as_deref(), Some(booked_id.as_str()));
        } else {
            assert!(by.is_none(), "a different amount is not a twin");
        }
    }
}

#[tokio::test]
async fn a_pending_row_the_walk_no_longer_returns_becomes_other_after_ten_days() {
    let (_d, store, acc) = store_with_account().await;
    let old = tx(None, TxStatus::Pending, "2026-12-01", "-1.00", None, "old");
    let recent = tx(
        None,
        TxStatus::Pending,
        "2026-12-15",
        "-2.00",
        None,
        "recent",
    );
    let outside = tx(
        None,
        TxStatus::Pending,
        "2026-11-01",
        "-3.00",
        None,
        "outside",
    );
    ingest(
        &store,
        &acc,
        &[old, recent, outside],
        "2026-12-16T10:00:00Z",
    )
    .await;
    let mut db = store.begin_write().await.expect("tx");
    let n = age_out_pending(
        &mut db,
        &acc,
        at("2026-12-20T10:00:00Z"),
        Some("2026-11-20".parse().expect("date")),
        "2026-12-10".parse().expect("date"),
    )
    .await
    .expect("age out");
    db.commit().await.expect("commit");
    assert_eq!(n, 1);
    let statuses: Vec<(String, String)> =
        sqlx::query("SELECT description, status FROM transactions ORDER BY description")
            .fetch_all(store.pool())
            .await
            .expect("rows")
            .iter()
            .map(|r| (r.get("description"), r.get("status")))
            .collect();
    assert_eq!(
        statuses,
        vec![
            ("old".into(), "other".into()),
            ("outside".into(), "pending".into()),
            ("recent".into(), "pending".into()),
        ]
    );
}
