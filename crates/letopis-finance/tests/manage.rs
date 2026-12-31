//! `accounts`, `label`, `include`, `disconnect`, `delete`: the user's management commands.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, Session};
use letopis_finance::provider::{Institution, ProviderAccount, SessionInfo};
use letopis_finance::store::Store;
use letopis_finance::{FinancePlugin, FixedClock};
use sqlx::Row;

const NOW: &str = "2026-12-20T10:00:00Z";
const SECRET_SESSION: &str = "sess-SECRET-0001";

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

fn session(id: &str, accounts: Vec<ProviderAccount>) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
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
    provider: Arc<FakeProvider>,
    store: Store,
}

/// A plugin where each scripted session has been connected and completed in turn.
async fn rig_with(sessions: Vec<SessionInfo>, delete_fails: bool) -> Rig {
    let n = sessions.len();
    let provider = Arc::new(FakeProvider {
        banks: vec![Institution {
            name: "DSK Bank".into(),
            country: "BG".into(),
            max_consent_secs: Some(7_776_000),
        }],
        sessions: std::sync::Mutex::new(sessions.into()),
        delete_fails: delete_fails.into(),
        ..FakeProvider::default()
    });
    let clock = Arc::new(FixedClock::new(NOW.parse().expect("time")));
    let plugin = FinancePlugin::with_provider(provider.clone(), clock);
    let mut s = Session::start(plugin).await;
    for _ in 0..n {
        s.run("connect", &["DSK Bank", "BG"])
            .await
            .expect("connect");
        let state = provider
            .started
            .lock()
            .expect("lock")
            .last()
            .expect("started")
            .state
            .clone();
        let address = format!("https://example.test/callback?code=c1&state={state}");
        s.run("complete", &[&address]).await.expect("complete");
    }
    let store = Store::open(s.dir.path()).await.expect("store");
    Rig { s, provider, store }
}

async fn rig() -> Rig {
    rig_with(vec![session(SECRET_SESSION, two_accounts())], false).await
}

async fn count(store: &Store, sql: &'static str) -> i64 {
    sqlx::query(sql)
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n")
}

async fn audit_rows(store: &Store, command: &str) -> Vec<(String, String)> {
    sqlx::query("SELECT before, after FROM audit WHERE command = ? ORDER BY id")
        .bind(command)
        .fetch_all(store.pool())
        .await
        .expect("audit")
        .iter()
        .map(|r| (r.get("before"), r.get("after")))
        .collect()
}

#[tokio::test]
async fn accounts_lists_numbers_flags_and_the_connection() {
    let mut r = rig().await;
    let out = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(
        out.contains("1. Main account BG80••••••••••••••5678 BGN | spending on | net worth on | connection 1 (DSK Bank, active, until 2027-03-01)"),
        "{out}"
    );
    assert!(out.contains("2. Savings BG11"), "{out}");
    assert!(
        out.contains("Connections:\n1. DSK Bank (BG), active, consent until 2027-03-01"),
        "{out}"
    );
    assert!(!out.contains(SECRET_SESSION), "{out}");
}

#[tokio::test]
async fn accounts_on_an_empty_store_points_to_connect() {
    let provider = Arc::new(FakeProvider::default());
    let clock = Arc::new(FixedClock::new(NOW.parse().expect("time")));
    let mut s = Session::start(FinancePlugin::with_provider(provider, clock)).await;
    let out = s.run("accounts", &[]).await.expect("accounts");
    assert!(out.contains("connect"), "{out}");
}

#[tokio::test]
async fn label_changes_the_row_and_is_audited_with_before_and_after() {
    let mut r = rig().await;
    r.s.run("label", &["2", "Rainy", "day"])
        .await
        .expect("label");
    let label: Option<String> = sqlx::query("SELECT label FROM accounts WHERE name = 'Savings'")
        .fetch_one(r.store.pool())
        .await
        .expect("row")
        .get("label");
    assert_eq!(label.as_deref(), Some("Rainy day"));
    let out = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(out.contains("2. Rainy day BG11"), "{out}");
    let rows = audit_rows(&r.store, "label").await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].0.contains("\"label\":null"), "{rows:?}");
    assert!(rows[0].1.contains("Rainy day"), "{rows:?}");
    // No text clears it again.
    r.s.run("label", &["2"]).await.expect("clear");
    let out = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(out.contains("2. Savings BG11"), "{out}");
    assert_eq!(audit_rows(&r.store, "label").await.len(), 2);
}

#[tokio::test]
async fn label_and_include_refuse_a_bad_number_or_word_and_change_nothing() {
    let mut r = rig().await;
    for args in [vec!["0", "x"], vec!["3", "x"], vec!["abc", "x"], vec![]] {
        assert!(r.s.run("label", &args).await.is_err(), "{args:?}");
    }
    for args in [
        vec!["1", "other", "on"],
        vec!["1", "spending", "maybe"],
        vec!["9", "spending", "on"],
        vec!["1", "spending"],
    ] {
        assert!(r.s.run("include", &args).await.is_err(), "{args:?}");
    }
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM audit WHERE command IN ('label','include')"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn include_flips_each_flag_on_its_own_and_is_audited() {
    let mut r = rig().await;
    r.s.run("include", &["1", "spending", "off"])
        .await
        .expect("include");
    r.s.run("include", &["2", "net-worth", "off"])
        .await
        .expect("include");
    let flags: Vec<(String, i64, i64)> = sqlx::query(
        "SELECT name, include_spending AS s, include_net_worth AS w FROM accounts ORDER BY name",
    )
    .fetch_all(r.store.pool())
    .await
    .expect("rows")
    .iter()
    .map(|x| (x.get("name"), x.get("s"), x.get("w")))
    .collect();
    assert_eq!(
        flags,
        [("Main account".into(), 0, 1), ("Savings".into(), 1, 0)]
    );
    let out = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(
        out.contains("1. Main account BG80••••••••••••••5678 BGN | spending off | net worth on"),
        "{out}"
    );
    assert!(out.contains("| spending on | net worth off"), "{out}");
    let rows = audit_rows(&r.store, "include").await;
    assert_eq!(rows.len(), 2);
    assert!(rows[0].1.contains("\"include_spending\":false"), "{rows:?}");
    r.s.run("include", &["1", "spending", "on"])
        .await
        .expect("on again");
}

/// Fills the first account with one row in each table that belongs to it.
async fn fill_first_account(store: &Store) {
    let id: String = sqlx::query("SELECT id FROM accounts WHERE name = 'Main account'")
        .fetch_one(store.pool())
        .await
        .expect("account")
        .get("id");
    for sql in [
        "INSERT INTO transactions (id, account_id, amount, currency, status, first_seen, last_seen) \
         VALUES ('t1', ?, '-1.00', 'BGN', 'booked', 'x', 'x')",
        "INSERT INTO balance_snapshots (id, account_id, kind, amount, currency, fetched_at) \
         VALUES ('b1', ?, 'closing', '5.00', 'BGN', 'x')",
        "INSERT INTO raw_records (id, account_id, kind, payload, received_at) \
         VALUES ('r1', ?, 'tx', '{}', 'x')",
        "INSERT INTO sync_state (account_id) VALUES (?)",
        "INSERT INTO sync_runs (id, started_at, account_id, outcome) VALUES ('s1', 'x', ?, 'ok')",
    ] {
        sqlx::query(sql)
            .bind(&id)
            .execute(store.pool())
            .await
            .expect("fill");
    }
}

const ROW_COUNTS: &str = "SELECT (SELECT COUNT(*) FROM transactions) + (SELECT COUNT(*) FROM \
    balance_snapshots) + (SELECT COUNT(*) FROM raw_records) + (SELECT COUNT(*) FROM sync_state) \
    + (SELECT COUNT(*) FROM sync_runs) AS n";

#[tokio::test]
async fn disconnect_ends_the_session_and_archives_but_keeps_the_history() {
    let mut r = rig().await;
    fill_first_account(&r.store).await;
    let out = r.s.run("disconnect", &["1"]).await.expect("disconnect");
    assert!(out.contains("2 account(s) archived"), "{out}");
    assert!(!out.contains(SECRET_SESSION), "{out}");
    assert_eq!(*r.provider.deleted.lock().expect("lock"), [SECRET_SESSION]);
    let status: String = sqlx::query("SELECT status FROM connections")
        .fetch_one(r.store.pool())
        .await
        .expect("row")
        .get("status");
    assert_eq!(status, "disconnected");
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM accounts WHERE status = 'archived'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM account_links WHERE unlinked_at IS NULL"
        )
        .await,
        0
    );
    assert_eq!(count(&r.store, ROW_COUNTS).await, 5);
    let rows = audit_rows(&r.store, "disconnect").await;
    assert_eq!(rows.len(), 1);
    assert!(!format!("{rows:?}").contains(SECRET_SESSION), "{rows:?}");
    assert!(rows[0].1.contains("\"bank_told\":true"), "{rows:?}");
    let listed = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(
        listed.contains("| archived | connection 1 (DSK Bank, disconnected"),
        "{listed}"
    );
    r.s.run("disconnect", &["1"]).await.expect_err("twice");
    r.s.run("disconnect", &["2"])
        .await
        .expect_err("no such connection");
}

#[tokio::test]
async fn a_provider_failure_disconnects_locally_keeps_the_id_and_a_retry_clears_it() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut r = rig_with(vec![session(SECRET_SESSION, two_accounts())], true).await;
    let out = r.s.run("disconnect", &["1"]).await.expect("disconnect");
    assert!(out.contains("The bank was not told"), "{out}");
    assert!(out.contains("run `disconnect 1` again to retry"), "{out}");
    assert!(!out.contains(SECRET_SESSION), "{out}");
    let (status, held): (String, Option<String>) =
        sqlx::query("SELECT status, session_id FROM connections")
            .fetch_one(r.store.pool())
            .await
            .map(|x| (x.get("status"), x.get("session_id")))
            .expect("row");
    assert_eq!(status, "disconnected");
    assert_eq!(held.as_deref(), Some(SECRET_SESSION));
    let rows = audit_rows(&r.store, "disconnect").await;
    assert!(rows[0].1.contains("\"bank_told\":false"), "{rows:?}");

    r.provider.delete_fails.store(false, SeqCst);
    let out = r.s.run("disconnect", &["1"]).await.expect("retry");
    assert!(!out.contains("not told"), "{out}");
    assert_eq!(r.provider.deleted.lock().expect("lock").len(), 2);
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM connections WHERE session_id IS NULL"
        )
        .await,
        1
    );
    r.s.run("disconnect", &["1"])
        .await
        .expect_err("already done");
    assert_eq!(r.provider.deleted.lock().expect("lock").len(), 2);
}

#[tokio::test]
async fn a_session_the_bank_no_longer_knows_counts_as_told() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut r = rig().await;
    r.provider.delete_revoked.store(true, SeqCst);
    let out = r.s.run("disconnect", &["1"]).await.expect("disconnect");
    assert!(!out.contains("not told"), "{out}");
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM connections WHERE session_id IS NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn delete_without_yes_changes_nothing_and_says_what_would_go() {
    let mut r = rig().await;
    fill_first_account(&r.store).await;
    let out = r.s.run("delete", &["1"]).await.expect("preview");
    assert!(
        out.contains("1 transaction(s), 1 balance(s), 1 raw record(s)"),
        "{out}"
    );
    assert!(out.contains("--yes"), "{out}");
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM accounts").await,
        2
    );
    assert_eq!(count(&r.store, ROW_COUNTS).await, 5);
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM audit WHERE command = 'delete'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn delete_with_yes_removes_the_account_and_its_rows_and_keeps_the_rest() {
    let mut r = rig().await;
    fill_first_account(&r.store).await;
    r.s.run("delete", &["1", "--yes"]).await.expect("delete");
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM accounts").await,
        1
    );
    assert_eq!(count(&r.store, ROW_COUNTS).await, 0);
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM account_links").await,
        1
    );
    // The other account still uses the connection, so it stays.
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM connections").await,
        1
    );
    let rows = audit_rows(&r.store, "delete").await;
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].0.contains("Main account") && rows[0].0.contains("\"transactions\":1"),
        "{rows:?}"
    );
    assert!(!format!("{rows:?}").contains(SECRET_SESSION), "{rows:?}");
}

#[tokio::test]
async fn deleting_the_last_account_of_an_open_connection_is_refused_without_a_trace() {
    let mut r = rig().await;
    fill_first_account(&r.store).await;
    for args in [vec!["all", "--yes"], vec!["all"]] {
        let e = r.s.run("delete", &args).await.expect_err("refused");
        assert!(
            e.contains("is the last one on connection 1 (DSK Bank)"),
            "{e}"
        );
        assert!(e.contains("run `disconnect 1` first"), "{e}");
        assert!(!e.contains(SECRET_SESSION), "{e}");
    }
    // One of two is fine: the other keeps the connection.
    r.s.run("delete", &["1", "--yes"])
        .await
        .expect("first goes");
    let e =
        r.s.run("delete", &["1", "--yes"])
            .await
            .expect_err("last one refused");
    assert!(e.contains("account 1 is the last one"), "{e}");
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM accounts").await,
        1
    );
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM connections").await,
        1
    );
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM audit WHERE command = 'delete'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn deleting_after_a_disconnect_needs_no_warning_and_a_bad_number_deletes_nothing() {
    let mut r = rig().await;
    r.s.run("disconnect", &["1"]).await.expect("disconnect");
    r.s.run("delete", &["3", "--yes"])
        .await
        .expect_err("bad number");
    r.s.run("delete", &["--yes"]).await.expect_err("no target");
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM accounts").await,
        2
    );
    r.s.run("delete", &["all", "--yes"]).await.expect("delete");
    assert_eq!(
        count(&r.store, "SELECT COUNT(*) AS n FROM connections").await,
        0
    );
}

#[tokio::test]
async fn a_failing_audit_write_deletes_and_disconnects_nothing() {
    let mut r = rig().await;
    fill_first_account(&r.store).await;
    sqlx::query(
        "CREATE TRIGGER no_audit BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT, 'no'); END",
    )
    .execute(r.store.pool())
    .await
    .expect("trigger");
    r.s.run("delete", &["all", "--yes"])
        .await
        .expect_err("audit fails");
    r.s.run("disconnect", &["1"])
        .await
        .expect_err("audit fails");
    r.s.run("label", &["1", "x"])
        .await
        .expect_err("audit fails");
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM accounts WHERE status = 'active' AND label IS NULL"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &r.store,
            "SELECT COUNT(*) AS n FROM connections WHERE status = 'active'"
        )
        .await,
        1
    );
    assert_eq!(count(&r.store, ROW_COUNTS).await, 5);
}

#[tokio::test]
async fn a_reconnect_after_a_disconnect_brings_the_account_back_with_its_label() {
    let mut r = rig().await;
    r.s.run("label", &["1", "Daily"]).await.expect("label");
    r.s.run("disconnect", &["1"]).await.expect("disconnect");
    r.provider
        .sessions
        .lock()
        .expect("lock")
        .push_back(session("sess-SECOND", two_accounts()));
    r.s.run("connect", &["DSK Bank", "BG"])
        .await
        .expect("connect");
    let state = r
        .provider
        .started
        .lock()
        .expect("lock")
        .last()
        .expect("started")
        .state
        .clone();
    let address = format!("https://example.test/callback?code=c2&state={state}");
    r.s.run("complete", &[&address]).await.expect("complete");
    let out = r.s.run("accounts", &[]).await.expect("accounts");
    assert!(
        out.contains(
            "1. Daily BG80••••••••••••••5678 BGN | spending on | net worth on | connection 2"
        ),
        "{out}"
    );
    assert!(!out.contains("archived"), "{out}");
    assert!(out.contains("1. DSK Bank (BG), disconnected"), "{out}");
}
