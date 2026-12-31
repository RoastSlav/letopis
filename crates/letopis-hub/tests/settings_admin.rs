//! The chat settings admin against the dev database. Skipped without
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
use std::sync::Arc;

use common::TestDatabase;
use jiff::tz::TimeZone;
use letopis_core::ports::{Clock, KvStore, SettingsAdmin, SettingsRepo};
use letopis_hub::SimClock;
use letopis_hub::settings_admin::HubSettingsAdmin;
use letopis_hub::settings_ops::{self, SettingsCtx};
use letopis_store::PgStore;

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
    _dir: tempfile::TempDir,
    store: Arc<PgStore>,
    clock: Arc<SimClock>,
    file: String,
    admin: HubSettingsAdmin,
}

impl Fixture {
    fn ctx<'a>(&'a self, env: &'a BTreeMap<String, String>) -> SettingsCtx<'a> {
        SettingsCtx {
            store: &*self.store,
            file_text: &self.file,
            env,
            key: None,
            clock: &*self.clock,
        }
    }
}

async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let store = Arc::new(PgStore::connect(&database.url()).await.unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, FILE).unwrap();
    let clock = Arc::new(SimClock::at(
        TimeZone::UTC,
        "2026-12-19T10:00:00Z".parse().unwrap(),
    ));
    let admin = HubSettingsAdmin::new(store.clone(), path, BTreeMap::new(), None, clock.clone());
    Some(Fixture {
        _database: database,
        _dir: dir,
        store,
        clock,
        file: FILE.to_string(),
        admin,
    })
}

#[tokio::test]
async fn show_a_section_matches_the_command_line() {
    let Some(f) = fixture().await else { return };
    let env = BTreeMap::new();
    let cli = settings_ops::get(&f.ctx(&env), Some("schedule"))
        .await
        .unwrap();
    assert_eq!(f.admin.show(Some("schedule")).await.unwrap(), cli);
}

#[tokio::test]
async fn show_without_a_section_lists_names_and_sizes() {
    let Some(f) = fixture().await else { return };
    let text = f.admin.show(None).await.unwrap();
    assert!(text.contains("schedule: 2 keys"), "{text}");
    assert!(text.contains("roles: 5 keys"), "{text}");
    assert!(!text.contains("08:30"), "{text}");
}

#[tokio::test]
async fn set_stores_a_change_by_discord_and_undo_and_history_mirror_the_cli() {
    let Some(f) = fixture().await else { return };
    let text = f.admin.set("schedule.morning", "07:00").await.unwrap();
    assert!(text.starts_with("set schedule.morning"), "{text}");
    let history = f.store.settings_history(5).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "discord");
    let env = BTreeMap::new();
    assert_eq!(
        f.admin.history(10).await.unwrap(),
        settings_ops::history(&f.ctx(&env), 10).await.unwrap()
    );
    let id = history[0].id.simple().to_string();
    let undone = f.admin.undo(&id[id.len() - 8..]).await.unwrap();
    assert!(undone.starts_with("undid "), "{undone}");
    let history = f.store.settings_history(5).await.unwrap();
    assert_eq!(history[0].by, "discord");
    assert!(history[0].undoes.is_some());
}

#[tokio::test]
async fn trust_and_untrust_log_the_chat_name_and_keep_the_replies() {
    let Some(f) = fixture().await else { return };
    // the chat's trust and untrust log the chat's own
    // name, so the history names the right place; the replies stay as they
    // were — the same words and the same tail as the command line's.
    let trusted = f.admin.trust("qwen", true).await.unwrap();
    assert!(trusted.contains("qwen is now trusted"), "{trusted}");
    let history = f.store.settings_history(5).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "discord");
    let untrusted = f.admin.untrust("qwen").await.unwrap();
    assert!(
        untrusted.contains("qwen is no longer trusted"),
        "{untrusted}"
    );
    let history = f.store.settings_history(5).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].by, "discord");
}

#[tokio::test]
async fn a_literal_secret_is_refused_with_the_server_hint_and_nothing_is_stored() {
    let Some(f) = fixture().await else { return };
    let text = f
        .admin
        .set("discord.token", "sk-live-LITERALVALUE")
        .await
        .unwrap();
    assert!(text.contains("letopis secret set"), "{text}");
    assert!(text.contains("delete that message"), "{text}");
    assert!(!text.contains("LITERALVALUE"), "{text}");
    assert!(f.store.settings_history(5).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_bad_path_is_a_refusal_reply_not_an_error() {
    let Some(f) = fixture().await else { return };
    let text = f.admin.set("schedule", "x").await.unwrap();
    assert!(text.starts_with("refused:"), "{text}");
    let text = f.admin.undo("zzzzzz").await.unwrap();
    assert!(text.starts_with("refused:"), "{text}");
}

#[tokio::test]
async fn apply_sets_the_restart_flag() {
    let Some(f) = fixture().await else { return };
    let text = f.admin.apply().await.unwrap();
    assert!(text.contains("restart requested"), "{text}");
    assert!(
        f.store
            .kv_get(settings_ops::RESTART_REQUESTED_KEY)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_hub_admin_reads_the_config_file_it_is_given() {
    let Some(f) = fixture().await else { return };
    let path = f._dir.path().join("letopis.toml");
    let admin = HubSettingsAdmin::from_config_file(f.store.clone(), path).unwrap();
    let text = admin.show(Some("schedule")).await.unwrap();
    assert!(text.contains("08:30"), "{text}");
}

#[tokio::test]
async fn show_masks_literal_secrets() {
    let Some(f) = fixture().await else { return };
    let one = f.admin.show(Some("discord")).await.unwrap();
    assert!(one.contains("<literal hidden>"), "{one}");
    assert!(!one.contains("literal-token"), "{one}");
    let all = f.admin.show(None).await.unwrap();
    assert!(!all.contains("literal-token"), "{all}");
}

#[tokio::test]
async fn long_show_and_history_replies_are_cut_to_the_limit() {
    let Some(f) = fixture().await else { return };
    let long = "v".repeat(3000);
    f.store
        .set_section(
            "answer",
            Some(serde_json::json!({ "note": long })),
            "test",
            f.clock.now(),
        )
        .await
        .unwrap();
    for i in 0..60 {
        f.store
            .set_section(
                "schedule",
                Some(serde_json::json!({ "morning": format!("07:{:02}", i % 60), "pad": long })),
                "test",
                f.clock.now(),
            )
            .await
            .unwrap();
    }
    for text in [
        f.admin.show(Some("schedule")).await.unwrap(),
        f.admin.history(60).await.unwrap(),
    ] {
        assert!(text.chars().count() <= 1900, "{}", text.chars().count());
        assert!(text.ends_with("… (cut)"), "{text}");
    }
}
