//! `letopis trust` / `untrust` and the guard on `settings set`. Skipped without `LETOPIS_TEST_DATABASE_URL`.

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
use letopis_core::ports::SettingsRepo;
use letopis_store::PgStore;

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

[providers.codex]
kind = "codex"
binary = "codex"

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

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn trust_needs_yes_and_settings_set_cannot_do_it() {
    let Some(f) = fixture().await else { return };
    let refused = letopis(
        f.path.clone(),
        &["settings", "set", "providers.codex.trusted", "true"],
    )
    .await;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("letopis trust codex"));

    let warned = letopis(f.path.clone(), &["trust", "codex"]).await;
    assert!(warned.status.success());
    let text = out(&warned);
    assert!(
        text.contains("may then receive sensitive personal data"),
        "{text}"
    );
    assert!(text.contains("Re-run with --yes to confirm."), "{text}");
    assert!(f.store.settings_history(10).await.unwrap().is_empty());

    let unknown = letopis(f.path.clone(), &["trust", "nope", "--yes"]).await;
    assert!(!unknown.status.success());

    let done = letopis(f.path.clone(), &["trust", "codex", "--yes"]).await;
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let rows = f.store.settings_history(10).await.unwrap();
    assert_eq!(rows.len(), 1);
    // the command line's trust logs its own name now.
    assert_eq!(rows[0].by, "cli");

    let off = letopis(f.path.clone(), &["untrust", "codex"]).await;
    assert!(off.status.success());
    assert_eq!(f.store.settings_history(10).await.unwrap().len(), 2);
}
