//! The SQLite store: creation, concurrent opens, upsert by identity.
#![allow(clippy::expect_used, clippy::panic)]

use jiff::Timestamp;
use letopis_finance::store::{ConnectionStatus, LOCK_FILE, NewAccount, NewConnection, Store};
use sqlx::Row;

fn account(identity: &str, uid: &str) -> NewAccount {
    NewAccount {
        identity: identity.into(),
        name: "Current".into(),
        iban_masked: Some("BG12••••••••1234".into()),
        iban_hash: Some("abc".into()),
        currency: "BGN".into(),
        kind: Some("CACC".into()),
        uid: uid.into(),
    }
}

#[tokio::test]
async fn a_fresh_data_dir_gets_every_table() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("open");
    assert!(dir.path().join("finance.sqlite").exists());
    let tables: [(&str, &'static str); 10] = [
        ("pending_auth", "SELECT COUNT(*) AS n FROM pending_auth"),
        ("connections", "SELECT COUNT(*) AS n FROM connections"),
        ("accounts", "SELECT COUNT(*) AS n FROM accounts"),
        ("account_links", "SELECT COUNT(*) AS n FROM account_links"),
        (
            "balance_snapshots",
            "SELECT COUNT(*) AS n FROM balance_snapshots",
        ),
        ("transactions", "SELECT COUNT(*) AS n FROM transactions"),
        ("raw_records", "SELECT COUNT(*) AS n FROM raw_records"),
        ("sync_state", "SELECT COUNT(*) AS n FROM sync_state"),
        ("sync_runs", "SELECT COUNT(*) AS n FROM sync_runs"),
        ("audit", "SELECT COUNT(*) AS n FROM audit"),
    ];
    for (table, sql) in tables {
        let n: i64 = sqlx::query(sql)
            .fetch_one(store.pool())
            .await
            .unwrap_or_else(|e| panic!("table {table}: {e}"))
            .get("n");
        assert_eq!(n, 0, "{table}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_racing_opens_of_a_fresh_dir_both_work() {
    let dir = tempfile::tempdir().expect("dir");
    let (a, b, c, d, e, f) = tokio::join!(
        Store::open(dir.path()),
        Store::open(dir.path()),
        Store::open(dir.path()),
        Store::open(dir.path()),
        Store::open(dir.path()),
        Store::open(dir.path())
    );
    e.expect("fifth");
    f.expect("sixth");
    let (a, b) = (a.expect("first"), b.expect("second"));
    c.expect("third");
    d.expect("fourth");
    let now = Timestamp::UNIX_EPOCH;
    let mut tx = a.pool().begin().await.expect("tx");
    a.upsert_account(&mut tx, &account("id-1", "u1"), now)
        .await
        .expect("upsert");
    tx.commit().await.expect("commit");
    assert_eq!(b.accounts().await.expect("list").len(), 1);
}

#[tokio::test]
async fn upsert_by_identity_keeps_the_label_and_the_row() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("open");
    let now = Timestamp::UNIX_EPOCH;
    let mut tx = store.pool().begin().await.expect("tx");
    let first = store
        .upsert_account(&mut tx, &account("id-1", "u1"), now)
        .await
        .expect("insert");
    tx.commit().await.expect("commit");
    store.set_label(&first, Some("Daily")).await.expect("label");
    sqlx::query("UPDATE accounts SET status = 'archived'")
        .execute(store.pool())
        .await
        .expect("archive");

    let mut tx = store.pool().begin().await.expect("tx");
    let second = store
        .upsert_account(&mut tx, &account("id-1", "u2"), now)
        .await
        .expect("upsert");
    tx.commit().await.expect("commit");

    assert_eq!(first, second);
    let all = store.accounts().await.expect("list");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].label.as_deref(), Some("Daily"));
    assert_eq!(all[0].status, "active");
}

#[test]
fn a_connections_debug_text_never_shows_the_session_id() {
    let c = NewConnection {
        aspsp: "DSK Bank".into(),
        country: "BG".into(),
        session_id: "sess-SECRET-0001".into(),
        valid_until: None,
        status: ConnectionStatus::Active,
    };
    let text = format!("{c:?}");
    assert!(!text.contains("sess-SECRET-0001"), "{text}");
    assert!(text.contains("DSK Bank"), "{text}");
}

#[tokio::test]
async fn open_fails_at_once_on_an_error_that_is_not_a_race() {
    let dir = tempfile::tempdir().expect("dir");
    let missing = dir.path().join("no-such-dir");
    let started = std::time::Instant::now();
    let result = Store::open(&missing).await;
    assert!(result.is_err());
    // A retried open would sleep for many seconds.
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[tokio::test]
async fn an_open_waits_while_another_process_holds_the_lock() {
    let dir = tempfile::tempdir().expect("dir");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.path().join(LOCK_FILE))
        .expect("lock file");
    lock.lock().expect("lock");
    let path = dir.path().to_owned();
    let opening = tokio::spawn(async move { Store::open(&path).await.map(|_| ()) });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!opening.is_finished(), "the open must wait for the lock");
    assert!(!dir.path().join("finance.sqlite").exists());
    drop(lock);
    tokio::time::timeout(std::time::Duration::from_secs(10), opening)
        .await
        .expect("finishes once released")
        .expect("joined")
        .expect("opened");
    assert!(dir.path().join("finance.sqlite").exists());
}

#[tokio::test]
async fn migration_0002_keeps_a_populated_database() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let dir = tempfile::tempdir().expect("dir");
    // A migrator holding only 0001, as it would be on a database made before 0002.
    let first = tempfile::tempdir().expect("dir");
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let name = std::fs::read_dir(&manifest)
        .expect("migrations")
        .map(|e| e.expect("entry").file_name())
        .find(|n| n.to_string_lossy().starts_with("0001_"))
        .expect("0001");
    std::fs::copy(manifest.join(&name), first.path().join(&name)).expect("copy");
    let old = sqlx::migrate::Migrator::new(first.path())
        .await
        .expect("migrator");
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("finance.sqlite"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .expect("pool");
    old.run(&pool).await.expect("0001 only");
    for sql in [
        "INSERT INTO connections (id, provider, aspsp, country, session_id, status, created_at) \
         VALUES ('c1', 'enable_banking', 'DSK Bank', 'BG', 'sess-KEEP', 'active', 'x')",
        "INSERT INTO accounts (id, identity, name, currency, status, created_at) \
         VALUES ('a1', 'id:1', 'One', 'BGN', 'active', 'x'), ('a2', 'id:2', 'Two', 'BGN', 'active', 'x')",
        "INSERT INTO account_links (account_id, connection_id, uid, linked_at) \
         VALUES ('a1', 'c1', 'u1', 'x'), ('a2', 'c1', 'u2', 'x')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("insert");
    }
    pool.close().await;

    let store = Store::open(dir.path()).await.expect("full migrate");
    let kept: String = sqlx::query("SELECT session_id FROM connections WHERE id = 'c1'")
        .fetch_one(store.pool())
        .await
        .expect("row")
        .get("session_id");
    assert_eq!(kept, "sess-KEEP");
    let links: i64 = sqlx::query("SELECT COUNT(*) AS n FROM account_links")
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n");
    assert_eq!(links, 2);
    let notnull: i64 = sqlx::query(
        "SELECT \"notnull\" AS nn FROM pragma_table_info('connections') WHERE name = 'session_id'",
    )
    .fetch_one(store.pool())
    .await
    .expect("pragma")
    .get("nn");
    assert_eq!(notnull, 0);
    sqlx::query("UPDATE connections SET session_id = NULL")
        .execute(store.pool())
        .await
        .expect("nullable now");
}

#[tokio::test]
async fn migration_0003_keeps_a_populated_database() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let dir = tempfile::tempdir().expect("dir");
    // A migrator holding only 0001 and 0002, as on a database made before 0003.
    let first = tempfile::tempdir().expect("dir");
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in std::fs::read_dir(&manifest).expect("migrations") {
        let name = entry.expect("entry").file_name();
        let n = name.to_string_lossy();
        if n.starts_with("0001_") || n.starts_with("0002_") {
            std::fs::copy(manifest.join(&name), first.path().join(&name)).expect("copy");
        }
    }
    let old = sqlx::migrate::Migrator::new(first.path())
        .await
        .expect("migrator");
    let options = SqliteConnectOptions::new()
        .filename(dir.path().join("finance.sqlite"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .expect("pool");
    old.run(&pool).await.expect("0001 and 0002 only");
    for sql in [
        "INSERT INTO accounts (id, identity, name, currency, status, created_at) \
         VALUES ('a1', 'id:1', 'One', 'BGN', 'active', 'x')",
        "INSERT INTO raw_records (id, account_id, kind, provider_id, payload, received_at) \
         VALUES ('r1', 'a1', 'transaction', 'ref-1', '{\"k\":1}', 'x'), \
                ('r2', 'a1', 'transaction', NULL, '{\"k\":2}', 'x')",
        "INSERT INTO transactions (id, account_id, amount, currency, status, booking_date, \
         counterparty, description, entry_reference, occurrence, first_seen, last_seen, raw_id) \
         VALUES ('t1', 'a1', '-1.50', 'BGN', 'booked', '2026-12-01', 'Shop', 'one', 'ref-1', 0, 'f1', 'l1', 'r1'), \
                ('t2', 'a1', '2.00', 'BGN', 'booked', '2026-12-02', NULL, 'two', 'ref-2', 0, 'f2', 'l2', NULL)",
        "INSERT INTO transactions (id, account_id, amount, currency, status, transaction_date, \
         description, fingerprint, occurrence, first_seen, last_seen, superseded_by, raw_id) \
         VALUES ('t3', 'a1', '-9.99', 'BGN', 'pending', '2026-12-03', 'three', 'fp', 1, 'f3', 'l3', 't1', 'r2')",
    ] {
        sqlx::query(sql).execute(&pool).await.expect("insert");
    }
    pool.close().await;

    let store = Store::open(dir.path()).await.expect("full migrate");
    let rows = sqlx::query(
        "SELECT id, amount, status, counterparty, description, entry_reference, fingerprint, \
         occurrence, first_seen, last_seen, superseded_by, raw_id FROM transactions ORDER BY id",
    )
    .fetch_all(store.pool())
    .await
    .expect("rows");
    assert_eq!(rows.len(), 3);
    let t = |i: usize, c: &str| rows[i].get::<Option<String>, _>(c);
    assert_eq!(t(0, "amount").as_deref(), Some("-1.50"));
    assert_eq!(t(0, "counterparty").as_deref(), Some("Shop"));
    assert_eq!(t(0, "entry_reference").as_deref(), Some("ref-1"));
    assert_eq!(t(0, "raw_id").as_deref(), Some("r1"));
    assert_eq!(t(0, "last_seen").as_deref(), Some("l1"));
    assert_eq!(t(1, "description").as_deref(), Some("two"));
    assert_eq!(t(1, "raw_id"), None);
    assert_eq!(t(2, "status").as_deref(), Some("pending"));
    assert_eq!(t(2, "fingerprint").as_deref(), Some("fp"));
    assert_eq!(rows[2].get::<Option<i64>, _>("occurrence"), Some(1));
    assert_eq!(t(2, "superseded_by").as_deref(), Some("t1"));
    assert_eq!(t(2, "first_seen").as_deref(), Some("f3"));
    let raws: i64 = sqlx::query("SELECT COUNT(*) AS n FROM raw_records")
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n");
    assert_eq!(raws, 2);
    let notnull: i64 = sqlx::query(
        "SELECT \"notnull\" AS nn FROM pragma_table_info('transactions') WHERE name = 'occurrence'",
    )
    .fetch_one(store.pool())
    .await
    .expect("pragma")
    .get("nn");
    assert_eq!(notnull, 0);
    sqlx::query(
        "INSERT INTO transactions (id, account_id, amount, currency, status, entry_reference, \
         occurrence, first_seen, last_seen) VALUES ('t4', 'a1', '1', 'BGN', 'booked', 'ref-4', NULL, 'x', 'x')",
    )
    .execute(store.pool())
    .await
    .expect("a NULL occurrence is accepted");
}
