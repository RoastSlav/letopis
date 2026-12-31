//! `complete`: the pasted redirect address becomes a connection and accounts.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, Session};
use jiff::Timestamp;
use letopis_finance::provider::{Institution, ProviderAccount, SessionInfo};
use letopis_finance::store::Store;
use letopis_finance::{FinancePlugin, FixedClock};
use sqlx::Row;

const NOW: &str = "2026-12-20T10:00:00Z";
const SECRET_SESSION: &str = "sess-SECRET-0001";
const SECRET_CODE: &str = "code-SECRET-77";

fn acc(uid: &str, hash: &str, name: &str, masked: &str) -> ProviderAccount {
    ProviderAccount {
        uid: uid.into(),
        name: Some(name.into()),
        currency: Some("BGN".into()),
        iban_masked: Some(masked.into()),
        iban_hash: Some(format!("iban-{hash}")),
        kind_raw: Some("CACC".into()),
        identification_hash: Some(hash.into()),
    }
}

fn session(accounts: Vec<ProviderAccount>) -> SessionInfo {
    SessionInfo {
        session_id: SECRET_SESSION.into(),
        valid_until: Some("2027-03-01T10:00:00Z".parse().expect("time")),
        accounts,
    }
}

fn two_accounts() -> Vec<ProviderAccount> {
    vec![
        acc("u1", "h1", "Main account", "BG80••••••••••••••5678"),
        acc("u2", "h2", "Savings", "BG11••••••••••••••9999"),
    ]
}

struct Rig {
    s: Session,
    clock: Arc<FixedClock>,
    provider: Arc<FakeProvider>,
}

async fn rig(sessions: Vec<SessionInfo>) -> Rig {
    let provider = Arc::new(FakeProvider {
        banks: vec![Institution {
            name: "DSK Bank".into(),
            country: "BG".into(),
            max_consent_secs: Some(7_776_000),
        }],
        sessions: std::sync::Mutex::new(sessions.into()),
        ..FakeProvider::default()
    });
    let clock = Arc::new(FixedClock::new(NOW.parse().expect("time")));
    let plugin = FinancePlugin::with_provider(provider.clone(), clock.clone());
    Rig {
        s: Session::start(plugin).await,
        clock,
        provider,
    }
}

impl Rig {
    /// Runs `connect` and returns the state the fake provider was given.
    async fn connect(&mut self) -> String {
        self.s
            .run("connect", &["DSK Bank", "BG"])
            .await
            .expect("connect");
        let started = self.provider.started.lock().expect("lock");
        started.last().expect("started").state.clone()
    }

    fn address(state: &str) -> String {
        format!("https://example.test/callback?code={SECRET_CODE}&state={state}")
    }
}

async fn count(store: &Store, sql: &'static str) -> i64 {
    sqlx::query(sql)
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n")
}

#[tokio::test]
async fn the_right_state_stores_a_connection_and_two_accounts() {
    let mut r = rig(vec![session(two_accounts())]).await;
    let state = r.connect().await;
    let out =
        r.s.run("complete", &[&Rig::address(&state)])
            .await
            .expect("complete");
    assert!(
        out.contains("1. Main account BG80••••••••••••••5678 BGN"),
        "{out}"
    );
    assert!(
        out.contains("2. Savings BG11••••••••••••••9999 BGN"),
        "{out}"
    );
    for secret in [SECRET_SESSION, SECRET_CODE, state.as_str()] {
        assert!(!out.contains(secret), "output leaked a secret: {out}");
    }
    let store = Store::open(r.s.dir.path()).await.expect("store");
    assert_eq!(count(&store, "SELECT COUNT(*) AS n FROM accounts").await, 2);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM account_links WHERE unlinked_at IS NULL"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM connections WHERE status = 'active'"
        )
        .await,
        1
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM pending_auth").await,
        0
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM audit WHERE command = 'complete'"
        )
        .await,
        1
    );
    let audit: String = sqlx::query("SELECT after FROM audit")
        .fetch_one(store.pool())
        .await
        .expect("audit")
        .get("after");
    assert!(!audit.contains(SECRET_SESSION));
}

#[tokio::test]
async fn complete_stores_the_iban_hash_of_every_account() {
    let mut r = rig(vec![session(two_accounts())]).await;
    let state = r.connect().await;
    r.s.run("complete", &[&Rig::address(&state)])
        .await
        .expect("complete");
    let store = Store::open(r.s.dir.path()).await.expect("store");
    let hashes: Vec<Option<String>> =
        sqlx::query("SELECT iban_hash FROM accounts ORDER BY created_at, rowid")
            .fetch_all(store.pool())
            .await
            .expect("hashes")
            .iter()
            .map(|r| r.get("iban_hash"))
            .collect();
    assert_eq!(hashes, vec![Some("iban-h1".into()), Some("iban-h2".into())]);
}

#[tokio::test]
async fn a_second_account_connected_later_re_marks_the_first_accounts_rows() {
    // The first login brings only the first account; the second brings both.
    let mut r = rig(vec![
        session(vec![acc(
            "u1",
            "h1",
            "Main account",
            "BG80••••••••••••••5678",
        )]),
        session(two_accounts()),
    ])
    .await;
    let state = r.connect().await;
    r.s.run("complete", &[&Rig::address(&state)])
        .await
        .expect("complete");
    let store = Store::open(r.s.dir.path()).await.expect("store");
    let first = store.accounts().await.expect("accounts");
    // A stored row whose counterparty is the account that connects later.
    sqlx::query(
        "INSERT INTO transactions (id, account_id, amount, currency, status, booking_date, \
         counterparty_iban_hash, first_seen, last_seen) \
         VALUES ('t1', ?, '50.00', 'BGN', 'booked', '2026-12-01', 'iban-h2', \
         '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(&first[0].id)
    .execute(store.pool())
    .await
    .expect("insert");
    let before: i64 = sqlx::query("SELECT transfer FROM transactions WHERE id = 't1'")
        .fetch_one(store.pool())
        .await
        .expect("before")
        .get("transfer");
    assert_eq!(before, 0, "the counterparty account was not known yet");
    // The second login brings the second account: its hash marks the stored row now.
    let state = r.connect().await;
    r.s.run("complete", &[&Rig::address(&state)])
        .await
        .expect("complete");
    let after: i64 = sqlx::query("SELECT transfer FROM transactions WHERE id = 't1'")
        .fetch_one(store.pool())
        .await
        .expect("after")
        .get("transfer");
    assert_eq!(after, 1, "the stored row is re-marked with the new hash");
}

#[tokio::test]
async fn a_wrong_or_old_state_is_refused_and_keeps_the_pending_row() {
    let mut r = rig(vec![session(two_accounts())]).await;
    let state = r.connect().await;
    let err =
        r.s.run(
            "complete",
            &[&Rig::address("0123456789abcdef0123456789abcdef")],
        )
        .await
        .expect_err("wrong state");
    assert!(err.contains("no matching login"), "{err}");
    assert!(
        !err.contains(SECRET_CODE) && !err.contains("0123456789abcdef"),
        "{err}"
    );

    let later: Timestamp = "2026-12-20T11:00:01Z".parse().expect("time");
    r.clock.set(later);
    let err =
        r.s.run("complete", &[&Rig::address(&state)])
            .await
            .expect_err("old state");
    assert!(err.contains("older than an hour"), "{err}");
    assert!(!err.contains(&state), "{err}");

    let store = Store::open(r.s.dir.path()).await.expect("store");
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM pending_auth").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM connections").await,
        0
    );
}

#[tokio::test]
async fn access_denied_prints_the_cancel_text() {
    let mut r = rig(vec![]).await;
    let out =
        r.s.run(
            "complete",
            &["https://example.test/callback?error=access_denied&state=x"],
        )
        .await
        .expect("cancel");
    assert!(out.contains("cancelled"), "{out}");
    let err =
        r.s.run("complete", &["not a url SECRETWORD"])
            .await
            .expect_err("bad");
    assert!(!err.contains("SECRETWORD"), "{err}");
}

#[tokio::test]
async fn a_reconnect_keeps_the_account_and_label_and_adds_a_link() {
    let mut r = rig(vec![session(two_accounts()), session(two_accounts())]).await;
    let state = r.connect().await;
    r.s.run("complete", &[&Rig::address(&state)])
        .await
        .expect("first");
    let store = Store::open(r.s.dir.path()).await.expect("store");
    let first = store.accounts().await.expect("accounts");
    store
        .set_label(&first[0].id, Some("Daily"))
        .await
        .expect("label");

    let state = r.connect().await;
    let out =
        r.s.run("complete", &[&Rig::address(&state)])
            .await
            .expect("second");
    assert!(out.contains("1. Daily "), "{out}");
    let after = store.accounts().await.expect("accounts");
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].id, first[0].id);
    assert_eq!(after[0].label.as_deref(), Some("Daily"));
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM account_links").await,
        4
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM account_links WHERE unlinked_at IS NULL"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM connections WHERE status = 'replaced'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM connections WHERE status = 'active'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn zero_accounts_prints_the_control_panel_hint_and_stores_an_empty_connection() {
    let mut r = rig(vec![session(vec![])]).await;
    let state = r.connect().await;
    let out =
        r.s.run("complete", &[&Rig::address(&state)])
            .await
            .expect("complete");
    assert!(out.contains("Control Panel"), "{out}");
    let store = Store::open(r.s.dir.path()).await.expect("store");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) AS n FROM connections WHERE status = 'empty'"
        )
        .await,
        1
    );
    assert_eq!(count(&store, "SELECT COUNT(*) AS n FROM accounts").await, 0);
}

#[tokio::test]
async fn a_failed_exchange_keeps_the_pending_state() {
    let mut r = rig(vec![]).await;
    let state = r.connect().await;
    let err =
        r.s.run("complete", &[&Rig::address(&state)])
            .await
            .expect_err("no session");
    assert!(!err.contains(SECRET_CODE), "{err}");
    let store = Store::open(r.s.dir.path()).await.expect("store");
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM pending_auth").await,
        1
    );
}

#[tokio::test]
async fn a_failing_audit_write_stores_nothing_and_keeps_the_pending_state() {
    let mut r = rig(vec![session(two_accounts())]).await;
    let state = r.connect().await;
    let store = Store::open(r.s.dir.path()).await.expect("store");
    sqlx::query(
        "CREATE TRIGGER no_audit BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT, 'no'); END",
    )
    .execute(store.pool())
    .await
    .expect("trigger");
    r.s.run("complete", &[&Rig::address(&state)])
        .await
        .expect_err("audit fails");
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM connections").await,
        0
    );
    assert_eq!(count(&store, "SELECT COUNT(*) AS n FROM accounts").await, 0);
    assert_eq!(
        count(&store, "SELECT COUNT(*) AS n FROM pending_auth").await,
        1
    );
}

#[tokio::test]
async fn consent_end_is_capped_at_180_days_and_clamped_to_the_bank_maximum() {
    let mut r = rig(vec![]).await;
    let now: Timestamp = NOW.parse().expect("time");
    let day = jiff::SignedDuration::from_secs(86_400);
    // The fake bank allows 90 days: clamped.
    r.connect().await;
    // A bank allowing a year: capped at 180 days.
    let provider = Arc::new(FakeProvider {
        banks: vec![Institution {
            name: "Long Bank".into(),
            country: "BG".into(),
            max_consent_secs: Some(31_536_000),
        }],
        ..FakeProvider::default()
    });
    let mut long = Session::start(FinancePlugin::with_provider(
        provider.clone(),
        Arc::new(FixedClock::new(now)),
    ))
    .await;
    long.run("connect", &["Long Bank", "BG"])
        .await
        .expect("connect");
    let sent = provider.started.lock().expect("lock");
    assert_eq!(sent[0].valid_until, now + day * 180);
    let first = r.provider.started.lock().expect("lock");
    assert_eq!(first[0].valid_until, now + day * 90);
}
