//! The secret commands. The database tests skip without `LETOPIS_TEST_DATABASE_URL`.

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

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use common::TestDatabase;
use jiff::tz::TimeZone;
use letopis_config::Secret;
use letopis_core::ports::{SecretRepo, SettingsRepo};
use letopis_hub::SimClock;
use letopis_hub::secret_box::MasterKey;
use letopis_hub::secret_ops;
use letopis_hub::settings_ops::SettingsCtx;
use letopis_store::PgStore;
use secrecy::ExposeSecret;
use serde_json::json;

const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const FILE: &str = "[discord]\ntoken = \"secret:discord_token\"\nowner_id = 42\n";
const PEM: &str = "-----BEGIN KEY-----\nAAAA\n-----END KEY-----";

struct Fixture {
    _database: TestDatabase,
    store: PgStore,
    env: BTreeMap<String, String>,
    clock: SimClock,
    key: Option<MasterKey>,
    file: String,
}

impl Fixture {
    fn ctx(&self) -> SettingsCtx<'_> {
        SettingsCtx {
            store: &self.store,
            file_text: &self.file,
            env: &self.env,
            key: self.key.as_ref(),
            clock: &self.clock,
        }
    }
}

async fn fixture(file: &str, with_key: bool) -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let store = PgStore::connect(&database.url()).await.unwrap();
    Some(Fixture {
        _database: database,
        store,
        env: BTreeMap::new(),
        clock: SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap()),
        key: with_key.then(|| MasterKey::from_secret(&Secret::new(KEY_HEX)).unwrap()),
        file: file.to_string(),
    })
}

#[test]
fn init_key_writes_a_private_key_file_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("master.key");
    let text = secret_ops::init_key(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 65);
    assert_eq!(bytes[64], b'\n');
    assert!(bytes[..64].iter().all(u8::is_ascii_hexdigit));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let shown = path.display().to_string();
    assert!(
        text.contains(&format!("master_key = \"file:{shown}\"")),
        "{text}"
    );
    assert!(!text.contains(std::str::from_utf8(&bytes[..64]).unwrap()));
    // A second call refuses and leaves the file as it was.
    let err = secret_ops::init_key(&path).unwrap_err().to_string();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // The key reads back as a master key.
    let text = String::from_utf8(bytes).unwrap();
    MasterKey::from_secret(&Secret::new(text)).unwrap();
}

#[test]
fn init_key_names_a_missing_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nope").join("master.key");
    let err = secret_ops::init_key(&path).unwrap_err().to_string();
    assert!(
        err.contains("nope") && err.contains("does not exist"),
        "{err}"
    );
    assert!(!dir.path().join("nope").exists());
}

#[tokio::test]
async fn set_stores_a_sealed_value_and_prints_no_value() {
    let Some(f) = fixture(FILE, true).await else {
        return;
    };
    let text = secret_ops::set(&f.ctx(), "discord_token", PEM)
        .await
        .unwrap();
    assert_eq!(text, "stored secret discord_token\n");
    let sealed = f.store.secret("discord_token").await.unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&sealed.ciphertext).contains("BEGIN"));
    let opened = f.key.as_ref().unwrap().open(&sealed).unwrap();
    assert_eq!(opened.expose_secret(), PEM);
    // Bad names and empty values are refused; so is a missing key.
    assert!(secret_ops::set(&f.ctx(), "Bad Name", "x").await.is_err());
    assert!(secret_ops::set(&f.ctx(), "ok", "").await.is_err());
    let g = fixture(FILE, false).await.unwrap();
    let err = secret_ops::set(&g.ctx(), "ok", "x")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("init-key"), "{err}");
}

#[tokio::test]
async fn list_shows_names_and_dates_only() {
    let Some(f) = fixture(FILE, true).await else {
        return;
    };
    assert_eq!(
        secret_ops::list(&f.ctx()).await.unwrap(),
        "no secrets stored\n"
    );
    secret_ops::set(&f.ctx(), "discord_token", "hunter2-value")
        .await
        .unwrap();
    let text = secret_ops::list(&f.ctx()).await.unwrap();
    assert_eq!(text, "discord_token  updated 2026-12-19 10:00:00Z\n");
    assert!(!text.contains("hunter2"), "{text}");
}

#[tokio::test]
async fn rm_refuses_a_referenced_secret_unless_forced() {
    let Some(f) = fixture(FILE, true).await else {
        return;
    };
    secret_ops::set(&f.ctx(), "discord_token", "v")
        .await
        .unwrap();
    secret_ops::set(&f.ctx(), "spare", "v").await.unwrap();
    let err = secret_ops::rm(&f.ctx(), "discord_token", false)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("discord.token (config file)"), "{err}");
    assert!(f.store.secret("discord_token").await.unwrap().is_some());
    assert_eq!(
        secret_ops::rm(&f.ctx(), "spare", false).await.unwrap(),
        "removed secret spare\n"
    );
    assert_eq!(
        secret_ops::rm(&f.ctx(), "spare", false).await.unwrap(),
        "no secret named spare\n"
    );
    let text = secret_ops::rm(&f.ctx(), "discord_token", true)
        .await
        .unwrap();
    assert_eq!(text, "removed secret discord_token\n");
    assert!(f.store.secret("discord_token").await.unwrap().is_none());
}

#[tokio::test]
async fn rm_sees_references_in_the_stored_settings_even_when_a_section_is_broken() {
    let Some(f) = fixture("[general]\n", true).await else {
        return;
    };
    secret_ops::set(&f.ctx(), "qwen_key", "v").await.unwrap();
    // Written past the checks: a provider section that does not validate.
    f.store
        .set_section(
            "providers",
            Some(json!({"qwen": {"api_key": "secret:qwen_key", "kind": 7}})),
            "test",
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let err = secret_ops::rm(&f.ctx(), "qwen_key", false)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("providers.qwen.api_key (stored settings)"),
        "{err}"
    );
}

#[test]
fn a_failed_key_write_removes_the_partial_file_so_a_retry_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("master.key");
    let err = secret_ops::write_new_private(&path, |file| {
        use std::io::Write;
        file.write_all(b"partial")?;
        Err(std::io::Error::other("disk full"))
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("disk full"), "{err}");
    assert!(!path.exists());
    secret_ops::write_new_private(&path, |_| Ok(())).unwrap();
}

#[test]
fn init_key_escapes_the_printed_path_as_a_toml_string() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("we\"ird\\dir");
    std::fs::create_dir(&path).unwrap();
    let text = secret_ops::init_key(&path.join("master.key")).unwrap();
    let line = text.lines().find(|l| l.starts_with("master_key")).unwrap();
    let table: toml::Table = toml::from_str(line).unwrap();
    assert_eq!(
        table["master_key"].as_str().unwrap(),
        format!("file:{}", path.join("master.key").display())
    );
}
