//! The walk: strategy, continuation pages, the cursor, resuming and balances, the IBAN
//! details fill and the own-transfer marking.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use common::{empty_account, store_with_account, store_with_connection, tx};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, ProviderTransaction, SessionInfo, SessionStatus, TxPage, TxQuery, TxStatus,
};
use letopis_finance::store::Store;
use letopis_finance::sync::{SyncReport, sync_account};
use sqlx::Row;

/// Answers each uid's scripted pages in order and records every transactions query.
#[derive(Default)]
struct Scripted {
    pages: Mutex<HashMap<String, VecDeque<Result<TxPage, ProviderError>>>>,
    queries: Mutex<Vec<TxQuery>>,
    balances: Mutex<Vec<Balance>>,
    details: Mutex<HashMap<String, ProviderAccount>>,
    details_calls: Mutex<Vec<String>>,
    /// When set, every `account_details` call fails with it.
    details_error: Mutex<Option<ProviderError>>,
}

impl Scripted {
    fn script(&self, pages: Vec<Result<TxPage, ProviderError>>) {
        self.script_for("u1", pages);
    }
    fn script_for(&self, uid: &str, pages: Vec<Result<TxPage, ProviderError>>) {
        self.pages
            .lock()
            .expect("lock")
            .insert(uid.to_owned(), pages.into());
    }
    /// Every `account_details` call fails with `e`.
    fn details_error(&self, e: ProviderError) {
        *self.details_error.lock().expect("lock") = Some(e);
    }
    /// The `account_details` answer for `uid`: the sync's IBAN fill stores its hash.
    fn script_details(&self, uid: &str, hash: &str, masked: Option<&str>) {
        self.details.lock().expect("lock").insert(
            uid.to_owned(),
            ProviderAccount {
                uid: uid.to_owned(),
                name: None,
                currency: None,
                iban_masked: masked.map(str::to_owned),
                iban_hash: Some(hash.to_owned()),
                kind_raw: None,
                identification_hash: None,
            },
        );
    }
    fn queries(&self) -> Vec<TxQuery> {
        self.queries.lock().expect("lock").clone()
    }
    fn details_calls(&self) -> Vec<String> {
        self.details_calls.lock().expect("lock").clone()
    }
}

fn page(txs: Vec<ProviderTransaction>, key: Option<&str>) -> Result<TxPage, ProviderError> {
    Ok(TxPage {
        transactions: txs,
        continuation_key: key.map(str::to_owned),
    })
}

#[async_trait]
impl Provider for Scripted {
    async fn application(&self) -> Result<Application, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn aspsps(&self, _: &str) -> Result<Vec<Institution>, ProviderError> {
        Ok(vec![])
    }
    async fn start_auth(&self, _: AuthRequest) -> Result<AuthStart, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn create_session(&self, _: &str) -> Result<SessionInfo, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn session(&self, _: &str) -> Result<SessionStatus, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn delete_session(&self, _: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn account_details(&self, uid: &str) -> Result<ProviderAccount, ProviderError> {
        self.details_calls
            .lock()
            .expect("lock")
            .push(uid.to_owned());
        if let Some(e) = self.details_error.lock().expect("lock").clone() {
            return Err(e);
        }
        Ok(self
            .details
            .lock()
            .expect("lock")
            .get(uid)
            .cloned()
            .unwrap_or_else(|| empty_account(uid)))
    }
    async fn balances(&self, _: &str) -> Result<Vec<Balance>, ProviderError> {
        Ok(self.balances.lock().expect("lock").clone())
    }
    async fn transactions(&self, uid: &str, q: TxQuery) -> Result<TxPage, ProviderError> {
        self.queries.lock().expect("lock").push(q);
        self.pages
            .lock()
            .expect("lock")
            .get_mut(uid)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(ProviderError::Invalid("no page scripted".into())))
    }
}

fn at(s: &str) -> Timestamp {
    s.parse().expect("time")
}

async fn run(p: &Scripted, store: &Store, acc: &str, now: &str) -> Result<SyncReport, String> {
    sync_account(store, p, acc, "u1", at(now), &TimeZone::UTC)
        .await
        .map_err(|e| e.to_string())
}

fn booked(r: &str, date: &str) -> ProviderTransaction {
    tx(Some(r), TxStatus::Booked, date, "-5.00", Some("Shop"), r)
}

async fn state(store: &Store) -> (Option<String>, i64, Option<String>) {
    let r = sqlx::query("SELECT covered_until, backfilled, continuation FROM sync_state")
        .fetch_one(store.pool())
        .await
        .expect("state");
    (
        r.get("covered_until"),
        r.get("backfilled"),
        r.get("continuation"),
    )
}

#[tokio::test]
async fn first_run_uses_longest_and_follows_pages_including_an_empty_one() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.script(vec![
        page(
            vec![booked("a", "2026-12-01"), booked("b", "2026-12-02")],
            Some("k1"),
        ),
        page(vec![], Some("k2")),
        page(vec![booked("c", "2026-12-03")], None),
    ]);
    let r = run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("sync");
    assert_eq!((r.counts.new, r.pages), (3, 3));
    let q = p.queries();
    assert!(q.iter().all(|q| q.strategy.as_deref() == Some("longest")));
    assert!(q.iter().all(|q| q.date_from.is_none()));
    let keys: Vec<_> = q.iter().map(|q| q.continuation_key.clone()).collect();
    assert_eq!(keys, vec![None, Some("k1".into()), Some("k2".into())]);
    assert_eq!(state(&store).await, (Some("2026-12-19".into()), 1, None));
}

#[tokio::test]
async fn later_runs_use_default_from_ten_days_before_the_covered_day() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("first");
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    let r = run(&p, &store, &acc, "2026-12-21T10:00:00Z")
        .await
        .expect("second");
    assert_eq!((r.counts.new, r.counts.unchanged), (0, 1));
    let q = &p.queries()[1];
    assert_eq!(q.strategy.as_deref(), Some("default"));
    assert_eq!(q.date_from, Some("2026-12-09".parse().expect("date")));
    assert_eq!(state(&store).await.0.as_deref(), Some("2026-12-20"));
    // A run on an earlier day never moves the covered day back.
    p.script(vec![page(vec![], None)]);
    run(&p, &store, &acc, "2026-12-19T10:00:00Z")
        .await
        .expect("third");
    assert_eq!(state(&store).await.0.as_deref(), Some("2026-12-20"));
}

#[tokio::test]
async fn an_interrupted_walk_resumes_from_the_saved_key_and_keeps_occurrences() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    let same = tx(
        None,
        TxStatus::Booked,
        "2026-12-05",
        "-2.00",
        Some("Cafe"),
        "Coffee",
    );
    p.script(vec![
        page(vec![booked("a", "2026-12-01"), same.clone()], Some("k1")),
        Err(ProviderError::Transient("down".into())),
    ]);
    assert!(run(&p, &store, &acc, "2026-12-20T10:00:00Z").await.is_err());
    // Nothing is marked covered, but the first page and its key are saved.
    assert_eq!(state(&store).await, (None, 0, Some("k1".into())));
    let outcome: String = sqlx::query("SELECT outcome FROM sync_runs")
        .fetch_one(store.pool())
        .await
        .expect("run")
        .get("outcome");
    assert_eq!(outcome, "failed");
    let reported: i64 = sqlx::query("SELECT new_count FROM sync_runs")
        .fetch_one(store.pool())
        .await
        .expect("run")
        .get("new_count");
    assert_eq!(reported, 0, "a failed run reports no new rows");

    p.script(vec![page(vec![same, booked("b", "2026-12-06")], None)]);
    let r = run(&p, &store, &acc, "2026-12-20T16:00:00Z")
        .await
        .expect("resume");
    let q = p.queries();
    assert_eq!(q[2].continuation_key.as_deref(), Some("k1"));
    assert_eq!(q[2].strategy.as_deref(), Some("longest"));
    assert_eq!(
        r.counts.new, 4,
        "the whole walk, including the rows stored before the break"
    );
    assert_eq!(r.counts.new_ids.len(), 4);
    assert_eq!(state(&store).await, (Some("2026-12-19".into()), 1, None));
    let n: i64 =
        sqlx::query("SELECT COUNT(*) AS n FROM transactions WHERE fingerprint IS NOT NULL")
            .fetch_one(store.pool())
            .await
            .expect("n")
            .get("n");
    assert_eq!(n, 2);
}

#[tokio::test]
async fn a_stale_continuation_key_restarts_the_walk_once() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.script(vec![
        page(vec![booked("a", "2026-12-01")], Some("k1")),
        Err(ProviderError::Transient("down".into())),
    ]);
    assert!(run(&p, &store, &acc, "2026-12-20T10:00:00Z").await.is_err());
    p.script(vec![
        Err(ProviderError::WrongContinuation),
        page(
            vec![booked("a", "2026-12-01"), booked("b", "2026-12-02")],
            None,
        ),
    ]);
    let r = run(&p, &store, &acc, "2026-12-20T16:00:00Z")
        .await
        .expect("restart");
    let q = p.queries();
    assert_eq!(q[2].continuation_key.as_deref(), Some("k1"));
    assert_eq!(q[3].continuation_key, None);
    assert_eq!((r.counts.new, r.counts.unchanged), (2, 1));
    // A second stale key in the same run is an error.
    p.script(vec![
        Err(ProviderError::WrongContinuation),
        Err(ProviderError::WrongContinuation),
    ]);
    assert!(run(&p, &store, &acc, "2026-12-21T10:00:00Z").await.is_err());
}

#[tokio::test]
async fn balances_are_stored_on_every_run_with_their_kind() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    let bal = |kind: &str, amount: &str| Balance {
        kind_raw: kind.into(),
        amount: amount.parse().expect("amount"),
        currency: "BGN".into(),
        reference_date: Some("2026-12-19".parse().expect("date")),
        raw: serde_json::json!({"balance_type": kind}),
    };
    *p.balances.lock().expect("lock") = vec![
        bal("CLBD", "100.50"),
        bal("XPCD", "90.00"),
        bal("PRCD", "1.00"),
    ];
    for day in ["2026-12-20", "2026-12-21"] {
        p.script(vec![page(vec![], None)]);
        let r = run(&p, &store, &acc, &format!("{day}T10:00:00Z"))
            .await
            .expect("sync");
        assert_eq!(r.balances, 3);
    }
    let kinds: Vec<String> =
        sqlx::query("SELECT kind FROM balance_snapshots ORDER BY fetched_at, rowid")
            .fetch_all(store.pool())
            .await
            .expect("rows")
            .iter()
            .map(|r| r.get("kind"))
            .collect();
    assert_eq!(
        kinds,
        [
            "booked",
            "available",
            "other",
            "booked",
            "available",
            "other"
        ]
    );
    let raws: i64 = sqlx::query("SELECT COUNT(*) AS n FROM raw_records WHERE kind = 'balance'")
        .fetch_one(store.pool())
        .await
        .expect("n")
        .get("n");
    assert_eq!(raws, 6);
}

#[tokio::test]
async fn a_completed_walk_ages_out_old_pending_rows_it_no_longer_returns() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    let old = tx(None, TxStatus::Pending, "2026-12-10", "-1.00", None, "old");
    let recent = tx(
        None,
        TxStatus::Pending,
        "2026-12-18",
        "-2.00",
        None,
        "recent",
    );
    p.script(vec![page(vec![old, recent.clone()], None)]);
    run(&p, &store, &acc, "2026-12-19T10:00:00Z")
        .await
        .expect("first");
    p.script(vec![page(vec![], None)]);
    run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("second");
    let rows: Vec<(String, String)> =
        sqlx::query("SELECT description, status FROM transactions ORDER BY description")
            .fetch_all(store.pool())
            .await
            .expect("rows")
            .iter()
            .map(|r| (r.get("description"), r.get("status")))
            .collect();
    assert_eq!(
        rows,
        vec![
            ("old".into(), "other".into()),
            ("recent".into(), "pending".into())
        ]
    );
}

#[tokio::test]
async fn a_stale_key_mid_run_keeps_the_rows_stored_before_it_in_the_new_ids() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.script(vec![
        page(vec![booked("a", "2026-12-01")], Some("k1")),
        Err(ProviderError::WrongContinuation),
        page(
            vec![booked("a", "2026-12-01"), booked("b", "2026-12-02")],
            None,
        ),
    ]);
    let r = run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("sync");
    assert_eq!(r.counts.new, 2);
    let ids: Vec<String> = sqlx::query("SELECT id FROM transactions ORDER BY entry_reference")
        .fetch_all(store.pool())
        .await
        .expect("rows")
        .iter()
        .map(|r| r.get("id"))
        .collect();
    assert_eq!(r.counts.new_ids, ids);
}

#[tokio::test]
async fn sync_fills_a_missing_iban_hash_with_one_details_call() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    p.script_details("u1", "ownhash", Some("BG80••••5678"));
    let r = run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("sync");
    assert_eq!(r.counts.new, 1);
    assert_eq!(p.details_calls(), vec!["u1".to_owned()], "one details call");
    let hash: Option<String> = sqlx::query("SELECT iban_hash FROM accounts WHERE id = ?")
        .bind(&acc)
        .fetch_one(store.pool())
        .await
        .expect("hash")
        .get("iban_hash");
    assert_eq!(hash.as_deref(), Some("ownhash"));
    let masked: Option<String> = sqlx::query("SELECT iban_masked FROM accounts WHERE id = ?")
        .bind(&acc)
        .fetch_one(store.pool())
        .await
        .expect("masked")
        .get("iban_masked");
    assert_eq!(masked.as_deref(), Some("BG80••••5678"));
    // The hash is known now: the next sync does not ask for details again.
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    run(&p, &store, &acc, "2026-12-21T10:00:00Z")
        .await
        .expect("second");
    assert_eq!(p.details_calls(), vec!["u1".to_owned()]);
}

/// A booked row whose counterparty IBAN hashes to `hash`.
fn tx_hashed(
    reference: &str,
    date: &str,
    amount: &str,
    party: &str,
    hash: &str,
) -> ProviderTransaction {
    let mut t = tx(
        Some(reference),
        TxStatus::Booked,
        date,
        amount,
        Some(party),
        reference,
    );
    t.counterparty_iban_hash = Some(hash.to_owned());
    t
}

#[tokio::test]
async fn a_transfer_between_two_own_accounts_is_marked_on_both_sides() {
    let (_d, store, _conn, ids) = store_with_connection("Test Bank").await;
    sqlx::query("UPDATE accounts SET iban_hash = 'h-a' WHERE id = ?")
        .bind(&ids[0])
        .execute(store.pool())
        .await
        .expect("hash a");
    sqlx::query("UPDATE accounts SET iban_hash = 'h-b' WHERE id = ?")
        .bind(&ids[1])
        .execute(store.pool())
        .await
        .expect("hash b");
    let p = Scripted::default();
    // Money out of u1 to u2, and the money in on u2: both sides are own transfers.
    p.script_for(
        "u1",
        vec![page(
            vec![tx_hashed(
                "r1",
                "2026-12-01",
                "-50.00",
                "Own savings",
                "h-b",
            )],
            None,
        )],
    );
    p.script_for(
        "u2",
        vec![page(
            vec![tx_hashed("r2", "2026-12-01", "50.00", "Own main", "h-a")],
            None,
        )],
    );
    sync_account(
        &store,
        &p,
        &ids[0],
        "u1",
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
    )
    .await
    .expect("sync u1");
    sync_account(
        &store,
        &p,
        &ids[1],
        "u2",
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
    )
    .await
    .expect("sync u2");
    let transfers: Vec<String> = sqlx::query(
        "SELECT entry_reference FROM transactions WHERE transfer = 1 ORDER BY entry_reference",
    )
    .fetch_all(store.pool())
    .await
    .expect("rows")
    .iter()
    .map(|r| r.get("entry_reference"))
    .collect();
    assert_eq!(transfers, vec!["r1".to_owned(), "r2".to_owned()]);
}

#[tokio::test]
async fn a_failing_details_call_does_not_wedge_the_sync() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    p.details_error(ProviderError::Transient("down".into()));
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    *p.balances.lock().expect("lock") = vec![Balance {
        kind_raw: "CLBD".into(),
        amount: "100.50".parse().expect("amount"),
        currency: "BGN".into(),
        reference_date: Some("2026-12-19".parse().expect("date")),
        raw: serde_json::json!({"balance_type": "CLBD"}),
    }];
    let r = run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("the sync goes on");
    assert_eq!(r.counts.new, 1, "the page is stored");
    assert_eq!(r.balances, 1, "the balances are stored");
    // The hash stays missing: the next sync asks for details again.
    p.script(vec![page(vec![booked("a", "2026-12-01")], None)]);
    run(&p, &store, &acc, "2026-12-21T10:00:00Z")
        .await
        .expect("the second sync");
    assert_eq!(
        p.details_calls(),
        vec!["u1".to_owned(), "u1".to_owned()],
        "details is tried again"
    );
    // A rate limit is still the pass's problem: the run stops to wait.
    p.details_error(ProviderError::RateLimited { retry_after: None });
    p.script(vec![page(vec![booked("b", "2026-12-02")], None)]);
    assert!(
        run(&p, &store, &acc, "2026-12-22T10:00:00Z").await.is_err(),
        "a rate limit still fails the run"
    );
}
