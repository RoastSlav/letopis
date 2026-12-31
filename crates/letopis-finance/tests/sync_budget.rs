//! The fetch budget, the pauses and the error handling: one conditional take per account
//! per day, the rate-limit pause, the re-login notice and the run's outcomes.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use common::{store_with_account, store_with_connection, tx};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, ProviderTransaction, SessionInfo, SessionStatus, TxPage, TxQuery, TxStatus,
};
use letopis_finance::store::Store;
use letopis_finance::sync::{Sink, Skip, SyncError, reauth_text, run_batch, take_fetch};
use sqlx::Row;

/// Answers each uid's scripted pages in order; balances are empty.
#[derive(Default)]
struct Scripted {
    pages: Mutex<HashMap<String, VecDeque<Result<TxPage, ProviderError>>>>,
    calls: Mutex<Vec<String>>,
}

impl Scripted {
    fn script(&self, uid: &str, pages: Vec<Result<TxPage, ProviderError>>) {
        self.pages
            .lock()
            .expect("lock")
            .insert(uid.to_owned(), pages.into());
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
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
        Ok(common::empty_account(uid))
    }
    async fn balances(&self, _: &str) -> Result<Vec<Balance>, ProviderError> {
        Ok(vec![])
    }
    async fn transactions(&self, uid: &str, _: TxQuery) -> Result<TxPage, ProviderError> {
        self.calls.lock().expect("lock").push(uid.to_owned());
        let mut pages = self.pages.lock().expect("lock");
        pages
            .get_mut(uid)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(ProviderError::Invalid("no page scripted".into())))
    }
}

/// Records the notices it was given. `Rec::job` records thresholds as the job does;
/// `Rec::cli` records nothing, like the CLI's printing sink.
struct Rec {
    notices: Mutex<Vec<String>>,
    record: bool,
}

impl Rec {
    fn job() -> Self {
        Self {
            notices: Mutex::new(Vec::new()),
            record: true,
        }
    }
    fn cli() -> Self {
        Self {
            notices: Mutex::new(Vec::new()),
            record: false,
        }
    }
    fn texts(&self) -> Vec<String> {
        self.notices.lock().expect("lock").clone()
    }
}

#[async_trait]
impl Sink for Rec {
    async fn send(&self, text: &str) -> Result<bool, SyncError> {
        self.notices.lock().expect("lock").push(text.to_owned());
        Ok(true)
    }
    fn record(&self) -> bool {
        self.record
    }
}

/// A sink whose notice is always refused, like a host that could not be reached.
struct Failing;

#[async_trait]
impl Sink for Failing {
    async fn send(&self, _: &str) -> Result<bool, SyncError> {
        Ok(false)
    }
    fn record(&self) -> bool {
        true
    }
}

fn at(s: &str) -> Timestamp {
    s.parse().expect("time")
}

fn page(txs: Vec<ProviderTransaction>, key: Option<&str>) -> Result<TxPage, ProviderError> {
    Ok(TxPage {
        transactions: txs,
        continuation_key: key.map(str::to_owned),
    })
}

fn booked(reference: &str, date: &str) -> ProviderTransaction {
    tx(
        Some(reference),
        TxStatus::Booked,
        date,
        "-5.00",
        Some("Shop"),
        reference,
    )
}

async fn text(store: &Store, sql: &'static str) -> String {
    sqlx::query(sql)
        .fetch_one(store.pool())
        .await
        .expect("query")
        .get::<String, _>("v")
}

#[tokio::test]
async fn the_fifth_sync_of_a_day_is_skipped_and_the_counter_resets_the_next_day() {
    let (_d, store, acc) = store_with_account().await;
    for _ in 0..4 {
        assert_eq!(
            take_fetch(&store, &acc, "2026-12-20", at("2026-12-20T10:00:00Z"), 4)
                .await
                .expect("take"),
            None
        );
    }
    assert_eq!(
        take_fetch(&store, &acc, "2026-12-20", at("2026-12-20T11:00:00Z"), 4)
            .await
            .expect("take"),
        Some(Skip::Budget)
    );
    // The next day starts a new count.
    assert_eq!(
        take_fetch(&store, &acc, "2026-12-21", at("2026-12-21T10:00:00Z"), 4)
            .await
            .expect("take"),
        None
    );
}

#[tokio::test]
async fn the_job_limit_leaves_one_fetch_for_the_manual_sync() {
    let (_d, store, acc) = store_with_account().await;
    for _ in 0..3 {
        assert_eq!(
            take_fetch(&store, &acc, "2026-12-20", at("2026-12-20T10:00:00Z"), 3)
                .await
                .expect("take"),
            None
        );
    }
    assert_eq!(
        take_fetch(&store, &acc, "2026-12-20", at("2026-12-20T11:00:00Z"), 3)
            .await
            .expect("take"),
        Some(Skip::Budget),
        "the job's fourth fetch of the day is refused"
    );
    assert_eq!(
        take_fetch(&store, &acc, "2026-12-20", at("2026-12-20T12:00:00Z"), 4)
            .await
            .expect("take"),
        None,
        "the manual sync takes the fourth"
    );
}

#[tokio::test]
async fn the_fetch_day_is_the_day_in_the_plugin_zone() {
    let (_d, store, _conn, ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    let tz = TimeZone::get("Europe/Sofia").expect("zone");
    // 23:30Z is already the next day in Sofia.
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T23:30:00Z"),
        &tz,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    for id in &ids {
        let day: String = sqlx::query("SELECT fetch_day AS v FROM sync_state WHERE account_id = ?")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .expect("day")
            .get("v");
        assert_eq!(day, "2026-12-21");
    }
}

#[tokio::test]
async fn a_rate_limit_pauses_six_hours_at_least_and_records_its_own_outcome() {
    for (retry, until) in [
        (Duration::from_secs(120), "2026-12-20T16:00:00Z"),
        (Duration::from_secs(7 * 3600), "2026-12-20T17:00:00Z"),
    ] {
        let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
        let p = Scripted::default();
        for uid in ["u1", "u2"] {
            p.script(
                uid,
                vec![Err(ProviderError::RateLimited {
                    retry_after: Some(retry),
                })],
            );
        }
        let out = run_batch(
            &store,
            &p,
            at("2026-12-20T10:00:00Z"),
            &TimeZone::UTC,
            3,
            None,
            &Rec::job(),
            None,
        )
        .await
        .expect("batch");
        assert_eq!(out.attempted, 2);
        assert!(
            out.lines.iter().any(|l| l.contains("rate limited")),
            "{:?}",
            out.lines
        );
        assert_eq!(
            text(&store, "SELECT paused_until AS v FROM sync_state LIMIT 1").await,
            until
        );
        let outcomes: Vec<String> = sqlx::query("SELECT outcome AS v FROM sync_runs")
            .fetch_all(store.pool())
            .await
            .expect("outcomes")
            .iter()
            .map(|r| r.get("v"))
            .collect();
        assert!(outcomes.iter().all(|o| o == "rate_limited"), "{outcomes:?}");
    }
}

#[tokio::test]
async fn a_rate_limit_without_retry_after_pauses_exactly_six_hours() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(
            uid,
            vec![Err(ProviderError::RateLimited { retry_after: None })],
        );
    }
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    assert_eq!(
        text(&store, "SELECT paused_until AS v FROM sync_state LIMIT 1").await,
        "2026-12-20T16:00:00Z",
        "a missing Retry-After waits the minimum, and does not panic"
    );
}

#[tokio::test]
async fn a_huge_retry_after_is_capped_at_thirty_days() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(
            uid,
            vec![Err(ProviderError::RateLimited {
                retry_after: Some(Duration::from_secs(400 * 24 * 3600)),
            })],
        );
    }
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    assert_eq!(
        text(&store, "SELECT paused_until AS v FROM sync_state LIMIT 1").await,
        "2027-01-19T10:00:00Z",
        "thirty days from 2026-12-20, and no overflow"
    );
}

#[tokio::test]
async fn consent_expired_marks_the_connection_and_notifies_once() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![Err(ProviderError::ConsentExpired)]);
    }
    let sink = Rec::job();
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &sink,
        None,
    )
    .await
    .expect("batch");
    assert_eq!((out.attempted, out.skipped), (1, 1));
    assert_eq!(
        sink.notices.lock().expect("lock").clone(),
        vec![reauth_text("Test Bank")],
        "exactly one notice, once per connection"
    );
    assert_eq!(
        text(&store, "SELECT status AS v FROM connections").await,
        "reauth_required"
    );
    assert!(
        out.lines.iter().any(|l| l.contains("needs a new login")),
        "{:?}",
        out.lines
    );
}

#[tokio::test]
async fn a_transient_failure_on_one_account_does_not_stop_the_other() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    p.script("u1", vec![Err(ProviderError::Transient("down".into()))]);
    p.script("u2", vec![page(vec![booked("r1", "2026-12-01")], None)]);
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!((out.attempted, out.new, out.skipped), (2, 1, 0));
    assert!(
        out.lines.iter().any(|l| l.contains("u1: failed")),
        "{:?}",
        out.lines
    );
    assert!(
        out.lines.iter().any(|l| l.contains("u2: +1 new")),
        "{:?}",
        out.lines
    );
    assert_eq!(p.calls(), vec!["u1", "u2"]);
}

#[tokio::test]
async fn an_invalid_exchange_fails_the_account_and_is_logged() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    p.script("u1", vec![Err(ProviderError::Invalid("boom".into()))]);
    p.script("u2", vec![page(vec![], None)]);
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    assert!(
        out.lines
            .iter()
            .any(|l| l.contains("invalid exchange: boom")),
        "{:?}",
        out.lines
    );
    let run_row = sqlx::query(
        "SELECT outcome AS v, error AS e FROM sync_runs \
         WHERE account_id = (SELECT account_id FROM account_links WHERE uid = 'u1')",
    )
    .fetch_one(store.pool())
    .await
    .expect("run");
    let outcome: String = run_row.get("v");
    let error: String = run_row.get("e");
    assert_eq!(outcome, "failed");
    assert!(error.contains("invalid exchange: boom"), "{error}");
}

#[tokio::test]
async fn an_unfinished_run_is_marked_interrupted_when_a_sync_starts() {
    let (_d, store, _conn, ids) = store_with_connection("Test Bank").await;
    sqlx::query(
        "INSERT INTO sync_runs (id, started_at, account_id, outcome) \
         VALUES ('run-old', '2026-12-19T10:00:00Z', ?, 'running')",
    )
    .bind(&ids[0])
    .execute(store.pool())
    .await
    .expect("insert");
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![page(vec![], None)]);
    }
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Rec::job(),
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    let outcome: String = sqlx::query("SELECT outcome AS v FROM sync_runs WHERE id = 'run-old'")
        .fetch_one(store.pool())
        .await
        .expect("outcome")
        .get("v");
    assert_eq!(outcome, "interrupted");
}

async fn notified_reauth(store: &Store) -> i64 {
    sqlx::query("SELECT notified_reauth AS v FROM connections")
        .fetch_one(store.pool())
        .await
        .expect("flag")
        .get("v")
}

#[tokio::test]
async fn a_reauth_notice_that_failed_to_send_is_sent_by_the_next_pass_once() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![Err(ProviderError::ConsentExpired)]);
    }
    // The pass whose notice the host refuses: nothing is recorded.
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &Failing,
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 1);
    assert_eq!(notified_reauth(&store).await, 0);
    // The next pass sends it and records it, once.
    let sink = Rec::job();
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T11:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &sink,
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 0, "the connection is out of the targets now");
    assert_eq!(sink.texts(), vec![reauth_text("Test Bank")]);
    assert_eq!(notified_reauth(&store).await, 1);
    // And it is never sent twice.
    let second = Rec::job();
    run_batch(
        &store,
        &p,
        at("2026-12-20T12:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &second,
        None,
    )
    .await
    .expect("batch");
    assert!(second.texts().is_empty());
    assert_eq!(notified_reauth(&store).await, 1);
}

#[tokio::test]
async fn a_cli_sync_marks_the_connection_and_the_next_job_announces_it() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![Err(ProviderError::ConsentExpired)]);
    }
    // The CLI prints the notice and records nothing.
    let cli = Rec::cli();
    let out = run_batch(
        &store,
        &p,
        at("2026-12-20T10:00:00Z"),
        &TimeZone::UTC,
        4,
        None,
        &cli,
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 1);
    assert_eq!(cli.texts(), vec![reauth_text("Test Bank")]);
    assert_eq!(notified_reauth(&store).await, 0);
    // The next job pass announces it through the host.
    let job = Rec::job();
    run_batch(
        &store,
        &p,
        at("2026-12-20T11:00:00Z"),
        &TimeZone::UTC,
        3,
        None,
        &job,
        None,
    )
    .await
    .expect("batch");
    assert_eq!(job.texts(), vec![reauth_text("Test Bank")]);
    assert_eq!(notified_reauth(&store).await, 1);
}
