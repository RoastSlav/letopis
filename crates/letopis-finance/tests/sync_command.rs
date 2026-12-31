//! The `sync` command and the `sync` job over the protocol pipe: the counts printed per
//! account, one account on demand, and the job's summary text.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::{Session, tx};
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, ProviderTransaction, SessionInfo, SessionStatus, TxPage, TxQuery, TxStatus,
};
use letopis_finance::store::{ConnectionStatus, NewAccount, NewConnection, Store};
use letopis_finance::sync::expiry_text;
use letopis_finance::{Clock, FinancePlugin, FixedClock};
use sqlx::Row;

const NOW: &str = "2026-12-20T10:00:00Z";

/// Answers each uid's scripted pages in order and records the uids asked.
#[derive(Default)]
struct Scripted {
    pages: Mutex<HashMap<String, VecDeque<Result<TxPage, ProviderError>>>>,
    calls: Mutex<Vec<String>>,
}

impl Scripted {
    fn script(&self, uid: &str, page: ProviderTransaction) {
        self.pages.lock().expect("lock").insert(
            uid.to_owned(),
            vec![Ok(TxPage {
                transactions: vec![page],
                continuation_key: None,
            })]
            .into(),
        );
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
        self.pages
            .lock()
            .expect("lock")
            .get_mut(uid)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(ProviderError::Invalid("no page scripted".into())))
    }
}

/// Starts the plugin on a fresh data dir, then stores one active connection with the two
/// accounts (`u1`, `u2`) the scripted provider knows.
async fn rig(script: impl FnOnce(&Scripted)) -> (Session, Arc<Scripted>) {
    let p = Arc::new(Scripted::default());
    script(&p);
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(NOW.parse().expect("time")));
    let plugin = FinancePlugin::with_provider(p.clone(), Arc::clone(&clock));
    let s = Session::start(plugin).await;
    let store = Store::open(s.dir.path()).await.expect("store");
    let mut tx = store.begin_write().await.expect("tx");
    let conn = store
        .insert_connection(
            &mut tx,
            &NewConnection {
                aspsp: "Test Bank".into(),
                country: "BG".into(),
                session_id: "sess-test-1".into(),
                valid_until: None,
                status: ConnectionStatus::Active,
            },
            clock.now(),
        )
        .await
        .expect("connection");
    for (identity, uid) in [("h1", "u1"), ("h2", "u2")] {
        let id = store
            .upsert_account(
                &mut tx,
                &NewAccount {
                    identity: identity.into(),
                    name: uid.into(),
                    iban_masked: None,
                    iban_hash: None,
                    currency: "BGN".into(),
                    kind: None,
                    uid: uid.into(),
                },
                clock.now(),
            )
            .await
            .expect("account");
        store
            .link_account(&mut tx, &id, &conn, uid, clock.now())
            .await
            .expect("link");
    }
    tx.commit().await.expect("commit");
    (s, p)
}

fn booked(reference: &str) -> ProviderTransaction {
    tx(
        Some(reference),
        TxStatus::Booked,
        "2026-12-01",
        "-5.00",
        Some("Shop"),
        reference,
    )
}

#[tokio::test]
async fn sync_prints_the_counts_per_account() {
    let (mut s, _p) = rig(|p| {
        p.script("u1", booked("r1"));
        p.script("u2", booked("r2"));
    })
    .await;
    let out = s.run("sync", &[]).await.expect("sync");
    assert!(out.contains("u1: +1 new, 0 updated, 0 unchanged"), "{out}");
    assert!(out.contains("u2: +1 new, 0 updated, 0 unchanged"), "{out}");
}

#[tokio::test]
async fn sync_one_touches_only_that_account() {
    let (mut s, p) = rig(|p| {
        p.script("u1", booked("r1"));
        p.script("u2", booked("r2"));
    })
    .await;
    let out = s.run("sync", &["1"]).await.expect("sync");
    assert!(out.contains("u1: +1 new"), "{out}");
    assert!(!out.contains("u2"), "{out}");
    assert_eq!(p.calls(), vec!["u1"]);
}

#[tokio::test]
async fn the_sync_job_answers_the_summary() {
    let (mut s, _p) = rig(|p| {
        p.script("u1", booked("r1"));
        p.script("u2", booked("r2"));
    })
    .await;
    let summary = s.job("sync", NOW).await.expect("job");
    assert_eq!(summary, "2 accounts: +2 new, 0 updated; 0 skipped");
    assert!(s.notices().is_empty());
}

#[tokio::test]
async fn the_job_sends_the_expiry_notice_through_the_host_and_marks_it() {
    let (mut s, _p) = rig(|p| {
        p.script("u1", booked("r1"));
        p.script("u2", booked("r2"));
    })
    .await;
    let store = Store::open(s.dir.path()).await.expect("store");
    sqlx::query("UPDATE connections SET valid_until = '2026-12-27T10:00:00Z'")
        .execute(store.pool())
        .await
        .expect("update");
    let summary = s.job("sync", NOW).await.expect("job");
    assert_eq!(summary, "2 accounts: +2 new, 0 updated; 0 skipped");
    assert_eq!(
        s.notices(),
        vec![expiry_text(
            "Test Bank",
            "2026-12-27".parse().expect("date")
        )],
        "the job path sends the notice through the host"
    );
    let marked: i64 = sqlx::query("SELECT notified_7 AS n FROM connections")
        .fetch_one(store.pool())
        .await
        .expect("flags")
        .get("n");
    assert_eq!(marked, 1, "the job path records the threshold");
}

#[tokio::test]
async fn a_sync_while_a_pass_holds_the_lock_is_refused_and_changes_nothing() {
    let (mut s, p) = rig(|p| {
        p.script("u1", booked("r1"));
        p.script("u2", booked("r2"));
    })
    .await;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(s.dir.path().join("sync.lock"))
        .expect("lock file");
    lock.lock().expect("lock");
    let out = s.run("sync", &[]).await.expect("sync");
    assert!(out.contains("a sync is already running"), "{out}");
    let summary = s.job("sync", NOW).await.expect("job");
    assert!(summary.contains("a sync is already running"), "{summary}");
    let store = Store::open(s.dir.path()).await.expect("store");
    let runs: i64 = sqlx::query("SELECT COUNT(*) AS n FROM sync_runs")
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n");
    assert_eq!(runs, 0, "a refused pass changes nothing");
    drop(lock);
    let out = s.run("sync", &[]).await.expect("sync");
    assert!(out.contains("u1: +1 new"), "{out}");
    assert!(out.contains("u2: +1 new"), "{out}");
    assert_eq!(p.calls(), vec!["u1", "u2"]);
}
