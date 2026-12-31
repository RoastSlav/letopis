//! The CLI goes through the one settings loader: a stored section is read by every command,
//! and `migrate` reads the bootstrap only. Skipped without `LETOPIS_TEST_DATABASE_URL`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]
#![allow(
    clippy::print_stderr,
    reason = "the skip note and the cleanup guard go to stderr; there is no logging subscriber in a test binary"
)]

#[path = "../../letopis-hub/tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use common::TestDatabase;
use letopis_core::job::JobKind;
use letopis_core::ports::{JobQueue, SettingsRepo};
use letopis_store::PgStore;
use serde_json::json;

fn file_text(database_url: &str) -> String {
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "{database_url}"

[discord]
token = "tok"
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

[plugins]
dir = "/data/plugins"
"#
    )
}

struct Fixture {
    _database: TestDatabase,
    _dir: tempfile::TempDir,
    path: PathBuf,
    store: PgStore,
}

async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, file_text(&database.url())).unwrap();
    let store = PgStore::connect(&database.url()).await.unwrap();
    Some(Fixture {
        _database: database,
        _dir: dir,
        path,
        store,
    })
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
/// Runs `letopis --config <file> <args>`; the blocking spawn stays off the async threads.
async fn letopis(path: PathBuf, args: &'static [&'static str]) -> Output {
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_letopis"))
            .arg("--config")
            .arg(path)
            .args(args)
            .env_remove("LETOPIS_CONFIG")
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

async fn store_bad_overlay(store: &PgStore) {
    // A bootstrap key in the database is refused by the loader.
    store
        .set_section(
            "database",
            Some(json!({"url": "postgres://elsewhere/x"})),
            "test",
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn plugin_run_queues_no_price_refresh() {
    let Some(f) = fixture().await else { return };
    // The command fails on the unknown plugin — the error names it — and the build
    // before it queues no price-list refresh.
    let out = letopis(f.path.clone(), &["plugin", "run", "nosuch", "hello"]).await;
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("nosuch"), "{stderr}");
    assert_eq!(
        f.store.active(&[JobKind::pricing_refresh()]).await.unwrap(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_overlay_with_no_last_good_stops_commands_but_not_migrate() {
    let Some(f) = fixture().await else { return };
    // No earlier good load, so there is nothing to fall back to.
    store_bad_overlay(&f.store).await;
    let broken = letopis(f.path.clone(), &["vocab", "list"]).await;
    assert!(!broken.status.success());
    let stderr = String::from_utf8_lossy(&broken.stderr);
    assert!(stderr.contains("database"), "{stderr}");

    let migrated = letopis(f.path.clone(), &["migrate"]).await;
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    assert!(String::from_utf8_lossy(&migrated.stdout).contains("migrations applied"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_overlay_after_a_good_run_falls_back_with_a_warning() {
    let Some(f) = fixture().await else { return };
    let ok = letopis(f.path.clone(), &["vocab", "list"]).await;
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    store_bad_overlay(&f.store).await;
    let again = letopis(f.path.clone(), &["vocab", "list"]).await;
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert!(stderr.contains("last good"), "{stderr}");
    assert!(stderr.contains("database"), "{stderr}");
}
