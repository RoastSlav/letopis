//! `letopis eval --cases`: a missing or unparseable cases file is reported as an
//! error naming the path as typed — never a panic, never a silent empty run. Skipped without `LETOPIS_TEST_DATABASE_URL`.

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

/// The config for the eval tests: temp data and vault dirs, one local openai
/// provider on every role, the pricing fetch off, the database URL given.
fn file_text(database_url: &str, data_dir: &str, vault_dir: &str) -> String {
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "{data_dir}"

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
dir = "{vault_dir}"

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

[pricing]
litellm = false
"#
    )
}

struct Fixture {
    _database: TestDatabase,
    _dir: tempfile::TempDir,
    path: PathBuf,
}

async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(
        &path,
        file_text(
            &database.url(),
            &dir.path().join("data").display().to_string(),
            &dir.path().join("vault").display().to_string(),
        ),
    )
    .unwrap();
    Some(Fixture {
        _database: database,
        _dir: dir,
        path,
    })
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
/// Runs `letopis --config <file> <args>`; the blocking spawn stays off the async threads.
async fn letopis(path: PathBuf, args: Vec<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_letopis"))
            .arg("--config")
            .arg(path)
            .args(&args)
            .env_remove("LETOPIS_CONFIG")
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

/// A missing cases file and a file that is not JSON both fail the run with an
/// error naming the path as the user typed it — and no content of the file.
#[tokio::test(flavor = "multi_thread")]
async fn eval_cases_reports_a_missing_and_a_bad_file() {
    let Some(f) = fixture().await else { return };
    // A missing path: non-zero exit, the error names the path as typed.
    let missing = f._dir.path().join("no-such-cases.json");
    let missing_text = missing.display().to_string();
    let out = letopis(
        f.path.clone(),
        vec![
            "eval".to_string(),
            "--cases".to_string(),
            missing_text.clone(),
        ],
    )
    .await;
    assert!(!out.status.success(), "a missing cases file is an error");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("reading golden cases from"),
        "the read error names what failed: {stderr}"
    );
    assert!(
        stderr.contains(&missing_text),
        "the error names the path as typed: {stderr}"
    );
    // A file holding `not json`: the parse error names the path too, and never
    // the file's content.
    let bad = f._dir.path().join("bad-cases.json");
    std::fs::write(&bad, "not json").unwrap();
    let bad_text = bad.display().to_string();
    let out = letopis(
        f.path.clone(),
        vec!["eval".to_string(), "--cases".to_string(), bad_text.clone()],
    )
    .await;
    assert!(
        !out.status.success(),
        "an unparseable cases file is an error"
    );
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("parsing golden cases from"),
        "the parse error names what failed: {stderr}"
    );
    assert!(
        stderr.contains(&bad_text),
        "the error names the path as typed: {stderr}"
    );
    assert!(
        !stderr.contains("not json"),
        "the error carries no content of the file: {stderr}"
    );
}
