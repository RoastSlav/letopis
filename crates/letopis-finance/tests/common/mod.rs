//! Shared test helpers: the committed test-only key pair (never a real application's key).
#![allow(dead_code, missing_docs)]

pub const TEST_PRIVATE_KEY: &str = include_str!("../fixtures/test_key.pem");
pub const TEST_PUBLIC_KEY: &str = include_str!("../fixtures/test_key.pub.pem");

use std::sync::Arc;

use jiff::Timestamp;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use letopis_finance::{EnableBankingClient, FixedClock, JwtSigner};
use serde_json::Value;
use wiremock::{Match, MockServer, Request};

pub const APP_ID: &str = "0b9c3a0e-6a4f-4d0e-9d3e-1d2f6f7a8b9c";

/// Installs the rustls provider reqwest needs (R10).
#[allow(deprecated, reason = "reqwest is built with rustls-no-provider (R10)")]
pub fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A client talking to `server`, signing with the test key.
pub fn client_for(server: &MockServer) -> EnableBankingClient {
    ring_provider();
    let clock = Arc::new(FixedClock::new(
        Timestamp::from_second(1_800_000_000).expect("timestamp"),
    ));
    let signer = JwtSigner::new(APP_ID, TEST_PRIVATE_KEY, clock).expect("key");
    let base = server.uri().parse().expect("uri");
    EnableBankingClient::new(base, Arc::new(signer)).expect("client")
}

/// Matches a request whose bearer token is a JWT signed with the test key for the test
/// application (the token is not time-checked: the test clock is fixed).
pub struct ValidBearer;

impl Match for ValidBearer {
    fn matches(&self, request: &Request) -> bool {
        let Some(value) = request.headers.get("authorization") else {
            return false;
        };
        let Some(token) = value.to_str().ok().and_then(|v| v.strip_prefix("Bearer ")) else {
            return false;
        };
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&["api.enablebanking.com"]);
        validation.validate_exp = false;
        let Ok(key) = DecodingKey::from_rsa_pem(TEST_PUBLIC_KEY.as_bytes()) else {
            return false;
        };
        decode::<Value>(token, &key, &validation).is_ok()
    }
}

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use letopis_finance::FinancePlugin;
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, SessionInfo, SessionStatus, TxPage, TxQuery,
};
use letopis_plugin_sdk::serve;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

/// One `capture.add` the plugin asked the host for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCapture {
    /// The stable key.
    pub key: String,
    /// The capture text.
    pub text: String,
    /// `said_at` as the plugin sent it, when it sent one.
    pub said_at: Option<String>,
}

/// A plugin served over a pipe, initialized with a temp data dir, driven like the host does.
pub struct Session {
    pub dir: tempfile::TempDir,
    write: WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<ReadHalf<tokio::io::DuplexStream>>>,
    next_id: u64,
    task: tokio::task::JoinHandle<()>,
    /// The texts the plugin asked the host to `notify`, in order.
    notices: Arc<Mutex<Vec<String>>>,
    /// The captures the plugin asked the host to add, in order.
    captures: Arc<Mutex<Vec<RecordedCapture>>>,
    /// When set, every `capture.add` comes back as an error (the test's "host is down").
    fail_captures: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn test_config() -> Value {
    json!({"application_id": APP_ID, "redirect_url": "https://example.test/callback", "country": "BG"})
}

impl Session {
    /// Starts `plugin` on a fresh data dir with the test config.
    pub async fn start(plugin: FinancePlugin) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        Self::start_in(plugin, dir, test_config()).await
    }

    /// Starts `plugin` on a fresh data dir with `config`.
    pub async fn start_with_config(plugin: FinancePlugin, config: Value) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        Self::start_in(plugin, dir, config).await
    }

    /// Starts `plugin` on an existing data dir.
    async fn start_in(plugin: FinancePlugin, dir: tempfile::TempDir, config: Value) -> Self {
        let (host_end, plugin_end) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_end);
        let task = tokio::spawn(async move {
            let _ = serve(plugin, pr, pw).await;
        });
        let (hr, write) = tokio::io::split(host_end);
        let mut s = Self {
            dir,
            write,
            lines: BufReader::new(hr).lines(),
            next_id: 0,
            task,
            notices: Arc::new(Mutex::new(Vec::new())),
            captures: Arc::new(Mutex::new(Vec::new())),
            fail_captures: Arc::new(AtomicBool::new(false)),
        };
        let init = json!({
            "protocol": 1, "plugin": "finance", "config": config, "secrets": {},
            "data_dir": s.dir.path(), "time_zone": "Europe/Sofia", "now": "2026-12-20T00:00:00Z",
        });
        let r = s.call("initialize", init).await;
        assert!(r.get("error").is_none(), "initialize failed: {r}");
        s
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write
            .write_all(format!("{req}\n").as_bytes())
            .await
            .expect("write");
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .expect("read")
                .expect("a response");
            let v: Value = serde_json::from_str(&line).expect("json");
            if v.get("method").is_some() {
                // A request from the plugin (`notify`/`log`/`capture.add`): answer it,
                // keep what the plugin asked for, and keep reading for our own response.
                if v["method"] == "notify" {
                    let text = v["params"]["text"].as_str().unwrap_or("").to_owned();
                    self.notices.lock().expect("lock").push(text);
                }
                if let Some(rid) = v.get("id") {
                    let resp = if v["method"] == "capture.add" {
                        let params = &v["params"];
                        self.captures.lock().expect("lock").push(RecordedCapture {
                            key: params["key"].as_str().unwrap_or("").to_owned(),
                            text: params["text"].as_str().unwrap_or("").to_owned(),
                            said_at: params["said_at"].as_str().map(str::to_owned),
                        });
                        if self.fail_captures.load(Ordering::SeqCst) {
                            json!({"jsonrpc": "2.0", "id": rid, "error": {
                                "code": -32000, "message": "the capture could not be saved"
                            }})
                        } else {
                            json!({"jsonrpc": "2.0", "id": rid, "result": {
                                "capture": "cap-recorded", "duplicate": false
                            }})
                        }
                    } else {
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}})
                    };
                    self.write
                        .write_all(format!("{resp}\n").as_bytes())
                        .await
                        .expect("write");
                }
                continue;
            }
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return v;
            }
        }
    }

    /// Runs a command; `Ok(output)` or `Err(message)`.
    pub async fn run(&mut self, command: &str, args: &[&str]) -> Result<String, String> {
        let r = self
            .call("command.run", json!({"command": command, "args": args}))
            .await;
        match r["result"]["output"].as_str() {
            Some(out) => Ok(out.to_owned()),
            None => Err(r["error"]["message"].as_str().unwrap_or("?").to_owned()),
        }
    }

    /// Runs a job at `now`; `Ok(summary)` or `Err(message)`.
    pub async fn job(&mut self, job: &str, now: &str) -> Result<String, String> {
        let r = self.call("job.run", json!({"job": job, "now": now})).await;
        match r["result"]["summary"].as_str() {
            Some(out) => Ok(out.to_owned()),
            None => Err(r["error"]["message"].as_str().unwrap_or("?").to_owned()),
        }
    }

    /// The notices the plugin sent, in order.
    pub fn notices(&self) -> Vec<String> {
        self.notices.lock().expect("lock").clone()
    }

    /// The captures the plugin asked the host to add, in order.
    pub fn captures(&self) -> Vec<RecordedCapture> {
        self.captures.lock().expect("lock").clone()
    }

    /// When `fail`, every `capture.add` comes back as an error until called with `false`.
    pub fn fail_captures(&self, fail: bool) {
        self.fail_captures.store(fail, Ordering::SeqCst);
    }
}

/// A scripted provider: fixed answers, and a record of what it was asked.
#[derive(Default)]
pub struct FakeProvider {
    pub application: Option<Application>,
    pub banks: Vec<Institution>,
    pub sessions: Mutex<VecDeque<SessionInfo>>,
    pub started: Mutex<Vec<AuthRequest>>,
    pub deleted: Mutex<Vec<String>>,
    pub delete_fails: std::sync::atomic::AtomicBool,
    pub delete_revoked: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Provider for FakeProvider {
    async fn application(&self) -> Result<Application, ProviderError> {
        self.application
            .clone()
            .ok_or(ProviderError::ApplicationInactive)
    }
    async fn aspsps(&self, _country: &str) -> Result<Vec<Institution>, ProviderError> {
        Ok(self.banks.clone())
    }
    async fn start_auth(&self, request: AuthRequest) -> Result<AuthStart, ProviderError> {
        self.started.lock().expect("lock").push(request);
        Ok(AuthStart {
            url: "https://bank.example.test/authorize?x=1".into(),
        })
    }
    async fn create_session(&self, _code: &str) -> Result<SessionInfo, ProviderError> {
        self.sessions
            .lock()
            .expect("lock")
            .pop_front()
            .ok_or_else(|| ProviderError::Invalid("no session scripted".into()))
    }
    async fn session(&self, _id: &str) -> Result<SessionStatus, ProviderError> {
        Err(ProviderError::Invalid("not scripted".into()))
    }
    async fn delete_session(&self, id: &str) -> Result<(), ProviderError> {
        self.deleted.lock().expect("lock").push(id.to_owned());
        use std::sync::atomic::Ordering::SeqCst;
        if self.delete_revoked.load(SeqCst) {
            Err(ProviderError::ConsentRevoked)
        } else if self.delete_fails.load(SeqCst) {
            Err(ProviderError::Transient("down".into()))
        } else {
            Ok(())
        }
    }
    async fn account_details(&self, _uid: &str) -> Result<ProviderAccount, ProviderError> {
        Err(ProviderError::Invalid("not scripted".into()))
    }
    async fn balances(&self, _uid: &str) -> Result<Vec<Balance>, ProviderError> {
        Ok(vec![])
    }
    async fn transactions(&self, _uid: &str, _q: TxQuery) -> Result<TxPage, ProviderError> {
        Ok(TxPage {
            transactions: vec![],
            continuation_key: None,
        })
    }
}

use letopis_finance::provider::{ProviderTransaction, TxStatus};
use letopis_finance::store::{ConnectionStatus, NewAccount, NewConnection, Store};

/// A store in a temp dir with one account; returns the account id too.
pub async fn store_with_account() -> (tempfile::TempDir, Store, String) {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    let mut tx = store.begin_write().await.expect("tx");
    let id = store
        .upsert_account(
            &mut tx,
            &NewAccount {
                identity: "h1".into(),
                name: "Main".into(),
                iban_masked: None,
                iban_hash: None,
                currency: "BGN".into(),
                kind: None,
                uid: "u1".into(),
            },
            "2026-12-01T00:00:00Z".parse().expect("time"),
        )
        .await
        .expect("account");
    tx.commit().await.expect("commit");
    (dir, store, id)
}

/// A store in a temp dir with one active connection (`Test Bank`) and two accounts linked
/// to it (uids `u1`, `u2`); returns the dir, the store, the connection id and the account
/// ids.
pub async fn store_with_connection(aspsp: &str) -> (tempfile::TempDir, Store, String, Vec<String>) {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    let now = "2026-12-01T00:00:00Z".parse().expect("time");
    let mut tx = store.begin_write().await.expect("tx");
    let conn = store
        .insert_connection(
            &mut tx,
            &NewConnection {
                aspsp: aspsp.into(),
                country: "BG".into(),
                session_id: "sess-test-1".into(),
                valid_until: None,
                status: ConnectionStatus::Active,
            },
            now,
        )
        .await
        .expect("connection");
    let mut ids = Vec::new();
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
                now,
            )
            .await
            .expect("account");
        store
            .link_account(&mut tx, &id, &conn, uid, now)
            .await
            .expect("link");
        ids.push(id);
    }
    tx.commit().await.expect("commit");
    (dir, store, conn, ids)
}

/// A transaction; `reference` makes it identified by the bank's reference.
pub fn tx(
    reference: Option<&str>,
    status: TxStatus,
    date: &str,
    amount: &str,
    party: Option<&str>,
    text: &str,
) -> ProviderTransaction {
    let d: jiff::civil::Date = date.parse().expect("date");
    ProviderTransaction {
        entry_reference: reference.map(str::to_owned),
        status,
        booking_date: (status == TxStatus::Booked).then_some(d),
        value_date: None,
        transaction_date: (status != TxStatus::Booked).then_some(d),
        amount: amount.parse().expect("amount"),
        currency: "BGN".into(),
        counterparty: party.map(str::to_owned),
        counterparty_iban_hash: None,
        description: text.into(),
        raw: serde_json::json!({"ref": reference, "text": text, "amount": amount}),
    }
}

/// An account answer without an IBAN: the sync's details fill finds nothing to store.
pub fn empty_account(uid: &str) -> ProviderAccount {
    ProviderAccount {
        uid: uid.to_owned(),
        name: None,
        currency: None,
        iban_masked: None,
        iban_hash: None,
        kind_raw: None,
        identification_hash: None,
    }
}

// --- Direct store fixtures for the money tools' tests (SQLite rows, no provider). ---

/// Inserts an account row as the tools' tests need it.
#[allow(
    clippy::too_many_arguments,
    reason = "a fixture row has all the columns"
)]
pub async fn insert_account(
    store: &Store,
    id: &str,
    label: Option<&str>,
    name: &str,
    iban: Option<&str>,
    currency: &str,
    kind: Option<&str>,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO accounts (id, identity, label, name, iban_masked, currency, kind, status, \
         created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, '2026-12-01T00:00:00Z')",
    )
    .bind(id)
    .bind(id)
    .bind(label)
    .bind(name)
    .bind(iban)
    .bind(currency)
    .bind(kind)
    .bind(status)
    .execute(store.pool())
    .await
    .expect("insert account");
}

/// Inserts a transaction row with its dates and supersession as given.
#[allow(
    clippy::too_many_arguments,
    reason = "a fixture row has all the columns"
)]
pub async fn insert_tx(
    store: &Store,
    id: &str,
    account_id: &str,
    amount: &str,
    currency: &str,
    status: &str,
    booking: Option<&str>,
    value: Option<&str>,
    transaction_date: Option<&str>,
    counterparty: Option<&str>,
    description: &str,
    superseded_by: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO transactions (id, account_id, amount, currency, status, booking_date, \
         value_date, transaction_date, counterparty, description, first_seen, last_seen, \
         superseded_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', ?)",
    )
    .bind(id)
    .bind(account_id)
    .bind(amount)
    .bind(currency)
    .bind(status)
    .bind(booking)
    .bind(value)
    .bind(transaction_date)
    .bind(counterparty)
    .bind(description)
    .bind(superseded_by)
    .execute(store.pool())
    .await
    .expect("insert transaction");
}

/// Inserts a booked own-transfer row (marked `transfer = 1`) with its counterparty.
pub async fn insert_tx_transfer(
    store: &Store,
    id: &str,
    account_id: &str,
    amount: &str,
    currency: &str,
    booking: &str,
    counterparty: &str,
) {
    sqlx::query(
        "INSERT INTO transactions (id, account_id, amount, currency, status, booking_date, \
         counterparty, transfer, first_seen, last_seen) \
         VALUES (?, ?, ?, ?, 'booked', ?, ?, 1, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(id)
    .bind(account_id)
    .bind(amount)
    .bind(currency)
    .bind(booking)
    .bind(counterparty)
    .execute(store.pool())
    .await
    .expect("insert transfer");
}

/// Inserts a balance snapshot row.
#[allow(
    clippy::too_many_arguments,
    reason = "a fixture row has all the columns"
)]
pub async fn insert_balance(
    store: &Store,
    id: &str,
    account_id: &str,
    kind: &str,
    amount: &str,
    currency: &str,
    reference_date: Option<&str>,
    fetched_at: &str,
) {
    sqlx::query(
        "INSERT INTO balance_snapshots (id, account_id, kind, amount, currency, reference_date, \
         fetched_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(account_id)
    .bind(kind)
    .bind(amount)
    .bind(currency)
    .bind(reference_date)
    .bind(fetched_at)
    .execute(store.pool())
    .await
    .expect("insert balance");
}

/// Inserts a transaction row whose description is NULL (the column allows it).
pub async fn insert_tx_null_description(
    store: &Store,
    id: &str,
    account_id: &str,
    amount: &str,
    booking: &str,
) {
    sqlx::query(
        "INSERT INTO transactions (id, account_id, amount, currency, status, booking_date, \
         first_seen, last_seen) VALUES (?, ?, ?, 'BGN', 'booked', ?, \
         '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(id)
    .bind(account_id)
    .bind(amount)
    .bind(booking)
    .execute(store.pool())
    .await
    .expect("insert transaction");
}

/// Inserts (or replaces) the account's `sync_state` row.
pub async fn insert_sync_state(
    store: &Store,
    account_id: &str,
    covered_until: Option<&str>,
    backfilled: bool,
    last_success: Option<&str>,
) {
    sqlx::query(
        "INSERT OR REPLACE INTO sync_state (account_id, covered_until, backfilled, last_success) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(account_id)
    .bind(covered_until)
    .bind(i64::from(backfilled))
    .bind(last_success)
    .execute(store.pool())
    .await
    .expect("insert sync state");
}
