//! `letopis web` over the built binary. Skipped without `LETOPIS_TEST_DATABASE_URL`.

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

#[path = "../../letopis-hub/tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use common::TestDatabase;

/// A password of 12+ characters, distinctive enough to never appear by accident.
const PASSWORD: &str = "correct-horse-battery-staple";
/// A valid 64-hex master key for the config's `[secrets]` section.
const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The config text, with or without the `[secrets]` section (the master key).
fn file_text(database_url: &str, with_key: bool) -> String {
    let secrets = if with_key {
        format!("\n[secrets]\nmaster_key = \"{KEY_HEX}\"\n")
    } else {
        String::new()
    };
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "{database_url}"
{secrets}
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
"#
    )
}

struct Fixture {
    _database: TestDatabase,
    _dir: tempfile::TempDir,
    path: PathBuf,
    path_without_key: PathBuf,
}

async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, file_text(&database.url(), true)).unwrap();
    let path_without_key = dir.path().join("letopis-no-key.toml");
    std::fs::write(&path_without_key, file_text(&database.url(), false)).unwrap();
    Some(Fixture {
        _database: database,
        _dir: dir,
        path,
        path_without_key,
    })
}

/// The password on stdin, then the command.
#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
async fn letopis_web(path: PathBuf, args: &'static [&'static str]) -> Output {
    let password = format!("{PASSWORD}\n");
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_letopis"))
            .arg("--config")
            .arg(path)
            .args(args)
            .env_remove("LETOPIS_CONFIG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(password.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// 1. `web init` with a piped password prints the setup text and exits 0; a
///    second `web init` exits 1 with the "use reset" text; the password is in
///    neither stream.
#[tokio::test(flavor = "multi_thread")]
async fn init_prints_the_setup_text_and_a_second_init_is_refused() {
    let Some(f) = fixture().await else { return };
    let first = letopis_web(f.path.clone(), &["web", "init"]).await;
    assert!(first.status.success(), "{}", err(&first));
    let text = out(&first);
    assert!(text.contains("web login set up"), "{text}");
    assert!(text.contains("authenticator key"), "{text}");
    assert!(text.contains("otpauth://totp/"), "{text}");
    assert!(text.contains("recovery codes"), "{text}");
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(!err(&first).contains(PASSWORD), "{}", err(&first));

    let second = letopis_web(f.path.clone(), &["web", "init"]).await;
    assert!(!second.status.success());
    assert!(
        err(&second).contains("use 'letopis web reset'"),
        "{}",
        err(&second)
    );
    assert!(!err(&second).contains(PASSWORD), "{}", err(&second));
}

/// 2. `web sessions` after init: no sessions yet, and the eight codes are left.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_shows_the_empty_store_and_the_code_count() {
    let Some(f) = fixture().await else { return };
    let init = letopis_web(f.path.clone(), &["web", "init"]).await;
    assert!(init.status.success(), "{}", err(&init));
    let list = letopis_web(f.path.clone(), &["web", "sessions"]).await;
    assert!(list.status.success(), "{}", err(&list));
    let text = out(&list);
    assert!(text.contains("no web sessions"), "{text}");
    assert!(text.contains("recovery codes left: 8"), "{text}");
    assert!(!text.contains(PASSWORD), "{text}");
}

/// 3. Without a master key `web init` refuses with the key hint, exit 1.
#[tokio::test(flavor = "multi_thread")]
async fn web_init_without_a_master_key_exits_1_with_the_key_hint() {
    let Some(f) = fixture().await else { return };
    let refused = letopis_web(f.path_without_key.clone(), &["web", "init"]).await;
    assert!(!refused.status.success());
    let stderr = err(&refused);
    assert!(stderr.contains("no master key"), "{stderr}");
    assert!(stderr.contains("letopis secret init-key"), "{stderr}");
    assert!(!stderr.contains(PASSWORD), "{stderr}");
}
