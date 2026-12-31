//! `letopis plugin list|approve|enable|disable`: the admin functions over a real
//! Postgres database and a temp plugin directory holding the built echo plugin. Skipped without
//! `LETOPIS_TEST_DATABASE_URL`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]
#![allow(
    clippy::print_stderr,
    reason = "the skip note goes to stderr; there is no logging subscriber in a test binary"
)]

mod common;
mod plugin_support;

use std::collections::BTreeMap;

use async_trait::async_trait;
use common::TestDatabase;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_config::Secret;
use letopis_core::error::StoreError;
use letopis_core::ports::{KvStore, PluginApprovalRepo, SecretRepo, SettingsRepo};
use letopis_hub::SimClock;
use letopis_hub::plugins::admin;
use letopis_hub::secret_box::MasterKey;
use letopis_hub::settings_ops::{self, SettingsCtx};
use letopis_store::PgStore;
use serde_json::{Value, json};

const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HINT: &str = "Re-run with --yes to confirm.";

const FILE: &str = r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "postgres://x/y"

[discord]
token = "literal-token"
owner_id = 42

[providers.qwen]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["qwen"]
check = ["qwen"]
chat = ["qwen"]
vision = ["qwen"]
tidy = ["qwen"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#;

struct Fixture {
    _database: TestDatabase,
    root: tempfile::TempDir,
    store: PgStore,
    env: BTreeMap<String, String>,
    clock: SimClock,
    file: String,
}

impl Fixture {
    fn ctx(&self) -> SettingsCtx<'_> {
        SettingsCtx {
            store: &self.store,
            file_text: &self.file,
            env: &self.env,
            key: None,
            clock: &self.clock,
        }
    }
}

/// A database, and a config file whose `plugins.dir` is a temp directory holding `echo`.
async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let store = PgStore::connect(&database.url()).await.unwrap();
    let root = tempfile::tempdir().unwrap();
    plugin_support::plant_echo(root.path(), str::to_string);
    let file = format!("{FILE}\n[plugins]\ndir = {:?}\n", root.path());
    Some(Fixture {
        _database: database,
        root,
        store,
        env: BTreeMap::new(),
        clock: SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap()),
        file,
    })
}

/// Without `--yes` the manifest summary and digest are shown and nothing is stored; with it
/// the digest is stored as the approval.
#[tokio::test]
async fn approve_writes_only_with_yes() {
    let Some(f) = fixture().await else { return };
    let text = admin::approve(&f.ctx(), &f.store, "echo", false, HINT)
        .await
        .unwrap();
    assert!(text.contains("secrets: echo_token"), "{text}");
    assert!(text.contains("commands: hello"), "{text}");
    assert!(text.contains("digest: "), "{text}");
    assert!(text.contains(HINT), "{text}");
    assert!(f.store.plugin_approval("echo").await.unwrap().is_none());

    let text = admin::approve(&f.ctx(), &f.store, "echo", true, HINT)
        .await
        .unwrap();
    let stored = f.store.plugin_approval("echo").await.unwrap().unwrap();
    assert!(text.contains(&stored.sha256), "{text}");
    assert_eq!(stored.sha256.len(), 64);

    let err = admin::approve(&f.ctx(), &f.store, "nope", true, HINT)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
}

/// `list` goes from not approved to approved, then shows `changed since approval` once the
/// program changed; stored secrets are marked.
#[tokio::test]
async fn list_shows_approval_changes_and_secrets() {
    let Some(f) = fixture().await else { return };
    let first = admin::list(&f.ctx(), &f.store).await.unwrap();
    assert!(
        first.contains("echo 0.1.0  disabled  not approved"),
        "{first}"
    );
    assert!(first.contains("secrets: echo_token ✗"), "{first}");
    assert!(
        first.contains("job capture every 15 min: never run"),
        "{first}"
    );

    admin::approve(&f.ctx(), &f.store, "echo", true, HINT)
        .await
        .unwrap();
    let key = MasterKey::from_secret(&Secret::new(KEY_HEX)).unwrap();
    let sealed = key
        .seal("echo_token", "tok", "2026-12-19T10:00:00Z".parse().unwrap())
        .unwrap();
    f.store.put_secret(&sealed).await.unwrap();
    let ok = admin::list(&f.ctx(), &f.store).await.unwrap();
    assert!(ok.contains("echo 0.1.0  disabled  approved"), "{ok}");
    assert!(ok.contains("secrets: echo_token ✓"), "{ok}");
    assert!(!ok.contains("tok\n"), "never a value: {ok}");

    let program = f.root.path().join("echo/letopis-plugin-echo");
    let mut bytes = std::fs::read(&program).unwrap();
    bytes.push(0);
    std::fs::write(&program, bytes).unwrap();
    let changed = admin::list(&f.ctx(), &f.store).await.unwrap();
    assert!(changed.contains("changed since approval"), "{changed}");
}

/// `enable` is one settings change that stores `plugins.echo.enabled = true`; `list` then
/// says enabled; `disable` is one more.
#[tokio::test]
async fn enable_and_disable_are_single_settings_changes() {
    let Some(f) = fixture().await else { return };
    let text = admin::set_enabled(&f.ctx(), "echo", true).await.unwrap();
    assert!(text.contains("letopis settings apply"), "{text}");
    let stored = f.store.settings_all().await.unwrap();
    let plugins = stored.iter().find(|(k, _)| k == "plugins").unwrap();
    assert_eq!(plugins.1, json!({"echo": {"enabled": true}}));
    let history = settings_ops::history(&f.ctx(), 10).await.unwrap();
    assert_eq!(history.lines().count(), 1, "{history}");
    assert!(
        admin::list(&f.ctx(), &f.store)
            .await
            .unwrap()
            .contains("  enabled  ")
    );

    admin::set_enabled(&f.ctx(), "echo", false).await.unwrap();
    assert!(
        admin::list(&f.ctx(), &f.store)
            .await
            .unwrap()
            .contains("  disabled  ")
    );
    assert_eq!(
        settings_ops::history(&f.ctx(), 10)
            .await
            .unwrap()
            .lines()
            .count(),
        2
    );

    // Enabling a plugin that is not in the directory is refused, nothing written.
    assert!(admin::set_enabled(&f.ctx(), "ghost", true).await.is_err());
    assert_eq!(
        settings_ops::history(&f.ctx(), 10)
            .await
            .unwrap()
            .lines()
            .count(),
        2
    );
}

/// The approval stores the digest that was shown: files swapped after it was computed are
/// not approved unseen, and `list` then says `changed since approval`.
#[tokio::test]
async fn the_shown_digest_is_the_one_stored() {
    let Some(f) = fixture().await else { return };
    let found = letopis_hub::plugins::find_plugin(f.root.path(), "echo").unwrap();
    let shown = letopis_hub::plugins::approval_digest(&found).await.unwrap();
    let program = f.root.path().join("echo/letopis-plugin-echo");
    let mut bytes = std::fs::read(&program).unwrap();
    bytes.push(7);
    std::fs::write(&program, bytes).unwrap();
    admin::approve_shown(
        &f.store,
        "echo",
        &shown,
        "2026-12-19T10:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        f.store
            .plugin_approval("echo")
            .await
            .unwrap()
            .unwrap()
            .sha256,
        shown
    );
    let text = admin::list(&f.ctx(), &f.store).await.unwrap();
    assert!(text.contains("changed since approval"), "{text}");
    let said = admin::approve(&f.ctx(), &f.store, "echo", true, HINT)
        .await
        .unwrap();
    assert!(said.contains("letopis settings apply"), "{said}");
}

/// A store whose settings reads fail: the fault for
/// `a_failed_enabled_read_stores_no_approval`. Every other method delegates to the
/// memory store, so the test can still read what was stored.
struct FailingSettingsStore {
    inner: std::sync::Arc<letopis_testkit::MemoryStore>,
}

#[async_trait]
impl SettingsRepo for FailingSettingsStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        Err(StoreError::Backend("the store is down".into()))
    }
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<letopis_core::settings::SettingsChange, StoreError> {
        self.inner.set_section(section, value, by, at).await
    }
    async fn settings_history(
        &self,
        limit: u32,
    ) -> Result<Vec<letopis_core::settings::SettingsChange>, StoreError> {
        self.inner.settings_history(limit).await
    }
    async fn settings_change(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<letopis_core::settings::SettingsChange>, StoreError> {
        self.inner.settings_change(id).await
    }
    async fn undo_setting(
        &self,
        id: uuid::Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<letopis_core::settings::SettingsChange, StoreError> {
        self.inner.undo_setting(id, by, at).await
    }
}

#[async_trait]
impl SecretRepo for FailingSettingsStore {
    async fn put_secret(
        &self,
        secret: &letopis_core::settings::SealedSecret,
    ) -> Result<(), StoreError> {
        self.inner.put_secret(secret).await
    }
    async fn secret(
        &self,
        name: &str,
    ) -> Result<Option<letopis_core::settings::SealedSecret>, StoreError> {
        self.inner.secret(name).await
    }
    async fn secrets(&self) -> Result<Vec<letopis_core::settings::SealedSecret>, StoreError> {
        self.inner.secrets().await
    }
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.inner.delete_secret(name).await
    }
}

#[async_trait]
impl KvStore for FailingSettingsStore {
    async fn kv_get(&self, key: &str) -> Result<Option<Value>, StoreError> {
        self.inner.kv_get(key).await
    }
    async fn kv_get_many(&self, keys: &[String]) -> Result<Vec<(String, Value)>, StoreError> {
        self.inner.kv_get_many(keys).await
    }
    async fn kv_set(&self, key: &str, value: &Value) -> Result<(), StoreError> {
        self.inner.kv_set(key, value).await
    }
    async fn kv_delete(&self, key: &str) -> Result<(), StoreError> {
        self.inner.kv_delete(key).await
    }
    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.kv_keys(prefix).await
    }
}

/// The enable nudge is read before the approval is stored (a): when the
/// settings read fails, the approve stores nothing at all — the user never ends up with
/// an approval and no way to start the plugin.
#[tokio::test]
async fn a_failed_enabled_read_stores_no_approval() {
    let dir = tempfile::tempdir().unwrap();
    plugin_support::plant_echo(dir.path(), str::to_string);
    let approvals = letopis_testkit::MemoryStore::new();
    let failing = FailingSettingsStore {
        inner: std::sync::Arc::new(letopis_testkit::MemoryStore::new()),
    };
    let file = format!("{FILE}\n[plugins]\ndir = {:?}\n", dir.path());
    let env = BTreeMap::new();
    let clock = SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap());
    let ctx = SettingsCtx {
        store: &failing,
        file_text: &file,
        env: &env,
        key: None,
        clock: &clock,
    };
    let shown = admin::preview(&ctx, "echo").await.unwrap();
    let err = admin::approve_web(&ctx, &approvals, "echo", &shown.digest)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("store backend"), "{err}");
    assert!(
        approvals.plugin_approval("echo").await.unwrap().is_none(),
        "a failed read stores no approval"
    );
}
