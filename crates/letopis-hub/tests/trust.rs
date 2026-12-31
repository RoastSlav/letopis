//! `trust` / `untrust` and the guard on `settings` against the dev database. Skipped without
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

use std::collections::BTreeMap;

use common::TestDatabase;
use jiff::tz::TimeZone;
use letopis_core::ports::SettingsRepo;
use letopis_hub::SimClock;
use letopis_hub::settings_ops::{self, SettingsCtx};
use letopis_store::PgStore;
use serde_json::json;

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
"#;

struct Fixture {
    _database: TestDatabase,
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

async fn fixture(file: &str) -> Option<Fixture> {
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
        file: file.to_string(),
    })
}

const WARN: &str = "Re-run with --yes to confirm.";

async fn rows(f: &Fixture) -> Vec<letopis_core::settings::SettingsChange> {
    f.store.settings_history(50).await.unwrap()
}

#[tokio::test]
async fn settings_set_refuses_to_trust_a_provider() {
    let Some(f) = fixture(FILE).await else { return };
    let err = settings_ops::set(&f.ctx(), "providers.codex.trusted", "true", "cli")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("letopis trust codex"), "{err}");
    assert!(rows(&f).await.is_empty());
    // Untrusting and unrelated keys stay open.
    settings_ops::set(&f.ctx(), "providers.codex.timeout_secs", "60", "cli")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_whole_table_set_cannot_smuggle_trust_in() {
    let Some(f) = fixture(FILE).await else { return };
    let err = settings_ops::set(&f.ctx(), "providers.codex", "{ trusted = true }", "cli").await;
    assert!(err.is_err(), "{err:?}");
    assert!(rows(&f).await.is_empty());
}

#[tokio::test]
async fn trust_without_yes_writes_nothing_and_warns() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::trust(&f.ctx(), "codex", false, WARN)
        .await
        .unwrap();
    assert!(text.contains("sensitive personal data"), "{text}");
    assert!(text.ends_with(WARN), "{text}");
    assert!(rows(&f).await.is_empty());
}

#[tokio::test]
async fn trust_with_yes_writes_one_row_by_cli_and_untrust_writes_false() {
    let Some(f) = fixture(FILE).await else { return };
    settings_ops::trust(&f.ctx(), "codex", true, WARN)
        .await
        .unwrap();
    let done = rows(&f).await;
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].by, "cli");
    assert_eq!(done[0].after, Some(json!({"codex": {"trusted": true}})));
    let again = settings_ops::trust(&f.ctx(), "codex", true, WARN)
        .await
        .unwrap();
    assert!(again.contains("already trusted"), "{again}");
    assert_eq!(rows(&f).await.len(), 1);

    settings_ops::untrust(&f.ctx(), "codex").await.unwrap();
    let done = rows(&f).await;
    assert_eq!(done.len(), 2);
    // The command line's untrust logs its own name too, beside the trust assert above.
    assert_eq!(done[0].by, "cli");
    assert_eq!(done[0].after, Some(json!({"codex": {"trusted": false}})));
}

#[tokio::test]
async fn an_unknown_provider_is_an_error() {
    let Some(f) = fixture(FILE).await else { return };
    assert!(
        settings_ops::trust(&f.ctx(), "nope", true, WARN)
            .await
            .is_err()
    );
    assert!(settings_ops::untrust(&f.ctx(), "nope").await.is_err());
    assert!(rows(&f).await.is_empty());
}

/// The settings file with a provider whose name holds a dot: the dotted
/// path syntax cannot express its keys, so trust and untrust pass the keys
/// already split.
fn dotted_file() -> String {
    format!(
        "{FILE}\n[providers.\"q.small\"]\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n"
    )
}

/// trusting and untrusting a dotted provider writes that provider's own
/// table — the stored section is `{"q.small": {"trusted": …}}` and no `q` key
/// exists above it — and the printed path quotes the dotted name so it reads
/// back unambiguously.
#[tokio::test]
async fn trusting_and_untrusting_a_dotted_provider_writes_that_provider() {
    let Some(f) = fixture(&dotted_file()).await else {
        return;
    };
    let trusted = settings_ops::trust(&f.ctx(), "q.small", true, WARN)
        .await
        .unwrap();
    assert!(
        trusted.contains("providers.\"q.small\".trusted"),
        "{trusted}"
    );
    let stored = f.store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].0, "providers");
    assert_eq!(stored[0].1, json!({"q.small": {"trusted": true}}));
    settings_ops::untrust(&f.ctx(), "q.small").await.unwrap();
    let stored = f.store.settings_all().await.unwrap();
    assert_eq!(stored[0].1, json!({"q.small": {"trusted": false}}));
}

#[tokio::test]
async fn undoing_an_untrust_is_refused() {
    let Some(f) = fixture(FILE).await else { return };
    settings_ops::trust(&f.ctx(), "codex", true, WARN)
        .await
        .unwrap();
    settings_ops::untrust(&f.ctx(), "codex").await.unwrap();
    let untrust_id = rows(&f).await[0].id.simple().to_string();
    let err = settings_ops::undo(
        &f.ctx(),
        &untrust_id[untrust_id.len() - 8..],
        "cli",
        settings_ops::Surface::Cli,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("letopis trust codex"), "{err}");
}

async fn break_database(f: &Fixture) {
    f.store
        .set_section(
            "database",
            Some(json!({"url": "postgres://elsewhere/x"})),
            "test",
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
}

/// Broken stored settings stay repairable: the file is the trust baseline.
#[tokio::test]
async fn a_broken_before_state_can_still_be_repaired() {
    let Some(f) = fixture(FILE).await else { return };
    break_database(&f).await;
    settings_ops::unset(&f.ctx(), "database.url", "cli")
        .await
        .unwrap();
}

/// With a broken before-state, trust beyond the file's baseline is still refused.
#[tokio::test]
async fn a_broken_before_state_cannot_trust_beyond_the_file() {
    let Some(f) = fixture(FILE).await else { return };
    // A wrongly typed key in the providers section breaks the stored state...
    f.store
        .set_section(
            "providers",
            Some(json!({"qwen": {"local": "notabool"}})),
            "test",
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    // ...and this write repairs it but would make qwen trusted (local defaults trust).
    let err = settings_ops::set(&f.ctx(), "providers.qwen.local", "true", "cli")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("letopis trust qwen"), "{err}");
}
