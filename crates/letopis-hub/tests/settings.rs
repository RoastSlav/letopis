//! The settings loader against the dev database: file + stored sections + sealed secrets, and
//! the fall back to the last good overlay. Skipped without `LETOPIS_TEST_DATABASE_URL`.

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

use std::path::{Path, PathBuf};

use common::TestDatabase;
use jiff::Timestamp;
use letopis_config::Secret;
use letopis_core::admin::AdminReply;
use letopis_core::chat::{ChannelRef, Outbound};
use letopis_core::job::JobKind;
use letopis_core::ports::{AppDirection, AppOutbox, JobQueue, KvStore, SecretRepo, SettingsRepo};
use letopis_hub::secret_box::MasterKey;
use letopis_hub::settings::{LAST_GOOD_KEY, load_config};
use letopis_store::PgStore;
use serde_json::{Map, Value, json};

const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn at() -> Timestamp {
    "2026-12-19T10:00:00Z".parse().unwrap()
}

/// The minimal valid file over `database_url`, with `extra` appended.
fn file_text(database_url: &str, extra: &str) -> String {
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
{extra}
"#
    )
}

struct Fixture {
    _database: TestDatabase,
    _dir: tempfile::TempDir,
    path: PathBuf,
    store: PgStore,
}

/// A fresh database seeded through its own connection, and a config file over it; `None`
/// when the test database is not configured.
async fn fixture(extra: &str) -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, file_text(&database.url(), extra)).unwrap();
    let store = PgStore::connect(&database.url()).await.unwrap();
    Some(Fixture {
        _database: database,
        _dir: dir,
        path,
        store,
    })
}

async fn set(store: &PgStore, section: &str, value: serde_json::Value) {
    store
        .set_section(section, Some(value), "test", at())
        .await
        .unwrap();
}

fn key() -> MasterKey {
    MasterKey::from_secret(&Secret::new(KEY_HEX)).unwrap()
}

async fn load(path: &Path) -> Result<letopis_hub::settings::Loaded, letopis_hub::HubError> {
    load_config(path).await
}

#[tokio::test]
async fn a_stored_section_beats_the_file() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    assert_eq!(loaded.config.schedule.morning.to_string(), "07:00:00");
    assert_eq!(loaded.report.db_sections, vec!["schedule".to_string()]);
    assert!(loaded.report.fallback.is_none());
}

#[tokio::test]
async fn a_sealed_secret_fills_a_secret_reference() {
    let extra = format!("[secrets]\nmaster_key = \"{KEY_HEX}\"\n");
    let Some(f) = fixture(&extra).await else {
        return;
    };
    let sealed = key().seal("discord_token", "from-the-vault", at()).unwrap();
    f.store.put_secret(&sealed).await.unwrap();
    set(
        &f.store,
        "discord",
        json!({"token": "secret:discord_token"}),
    )
    .await;
    let loaded = load(&f.path).await.unwrap();
    assert_eq!(loaded.config.discord.token.expose(), "from-the-vault");
}

#[tokio::test]
async fn stored_secrets_without_a_master_key_are_a_named_error() {
    let Some(f) = fixture("").await else { return };
    let sealed = key().seal("discord_token", "x", at()).unwrap();
    f.store.put_secret(&sealed).await.unwrap();
    let err = load(&f.path).await.err().unwrap().to_string();
    assert!(
        err.contains("secrets are stored but [secrets] master_key is not set"),
        "{err}"
    );
}

#[tokio::test]
async fn a_secret_that_cannot_be_opened_is_fatal_even_with_a_last_good() {
    let extra = format!("[secrets]\nmaster_key = \"{}\"\n", "ab".repeat(32));
    let Some(f) = fixture(&extra).await else {
        return;
    };
    f.store.kv_set(LAST_GOOD_KEY, &json!({})).await.unwrap();
    let sealed = key().seal("discord_token", "x", at()).unwrap();
    f.store.put_secret(&sealed).await.unwrap();
    let err = load(&f.path).await.err().unwrap().to_string();
    assert!(err.contains("discord_token"), "{err}");
}

#[tokio::test]
async fn a_stored_bootstrap_key_is_refused() {
    let Some(f) = fixture("").await else { return };
    set(
        &f.store,
        "database",
        json!({"url": "postgres://elsewhere/x"}),
    )
    .await;
    let err = load(&f.path).await.err().unwrap().to_string();
    assert!(err.contains("database"), "{err}");
}

#[tokio::test]
async fn a_good_load_records_last_good_and_a_bad_overlay_falls_back_to_it() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    load(&f.path).await.unwrap();
    assert_eq!(
        f.store.kv_get(LAST_GOOD_KEY).await.unwrap(),
        Some(json!({"schedule": {"morning": "07:00"}}))
    );

    set(&f.store, "schedule", json!({"morning": "25:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    assert_eq!(loaded.config.schedule.morning.to_string(), "07:00:00");
    let why = loaded.report.fallback.unwrap();
    assert!(why.contains("schedule.morning"), "{why}");
    // The bad overlay did not replace the last good one.
    assert_eq!(
        f.store.kv_get(LAST_GOOD_KEY).await.unwrap(),
        Some(json!({"schedule": {"morning": "07:00"}}))
    );
}

#[tokio::test]
async fn an_empty_overlay_is_recorded_as_last_good() {
    let Some(f) = fixture("").await else { return };
    load(&f.path).await.unwrap();
    assert_eq!(
        f.store.kv_get(LAST_GOOD_KEY).await.unwrap(),
        Some(json!({}))
    );
}

#[tokio::test]
async fn a_bad_overlay_with_no_last_good_fails_with_its_error() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "25:00"})).await;
    let err = load(&f.path).await.err().unwrap().to_string();
    assert!(err.contains("schedule.morning"), "{err}");
}

#[tokio::test]
async fn build_from_keeps_the_settings_report() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    let hub = letopis_hub::Hub::build_from(loaded, std::sync::Arc::new(letopis_hub::NullChat))
        .await
        .unwrap();
    assert_eq!(hub.settings.db_sections, vec!["schedule".to_string()]);
    assert_eq!(hub.config_path, f.path);
    assert_eq!(hub.config.schedule.morning.to_string(), "07:00:00");
}

/// The build without the startup refresh: `letopis plugin run` uses it, so the
/// price-list job is not queued.
#[tokio::test]
async fn build_from_without_refresh_queues_no_price_refresh() {
    let Some(f) = fixture("").await else { return };
    let loaded = load(&f.path).await.unwrap();
    let _hub = letopis_hub::Hub::build_from_without_refresh(
        loaded,
        std::sync::Arc::new(letopis_hub::NullChat),
    )
    .await
    .unwrap();
    assert_eq!(
        f.store.active(&[JobKind::pricing_refresh()]).await.unwrap(),
        0
    );
}

/// The one build for `serve`: with the fixture's Discord token the hub carries
/// the chat router — an unknown platform is refused, where a `NullChat` would accept it —
/// and the price refresh is queued. With no platform at all (empty Discord token, no
/// `[telegram]`, no `[web]`) the hub keeps the `NullChat` and the send is accepted. With
/// `[web]` only, the app platform serves the hub: the app's channel is accepted and
/// stored, an unknown platform is refused.
#[tokio::test]
async fn serve_builds_the_chat_router_into_the_one_hub() {
    let Some(f) = fixture("").await else { return };
    let loaded = load(&f.path).await.unwrap();
    let report = loaded.report.clone();
    let hub = letopis_hub::serve::chat::build_for_serve(loaded)
        .await
        .unwrap();
    let err = hub
        .deps
        .chat
        .send(Outbound::text(ChannelRef("slack:1".to_string()), "hello"))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("no chat platform serves"), "{err}");
    assert_eq!(hub.config_path, f.path);
    assert_eq!(hub.settings, report);
    // The price refresh is queued: the unique key would hide a second queue, so the
    // count asserts the refresh is queued at all.
    assert_eq!(
        f.store.active(&[JobKind::pricing_refresh()]).await.unwrap(),
        1
    );

    let Some(f) = fixture("").await else { return };
    let mut loaded = load(&f.path).await.unwrap();
    loaded.config.discord.token = Secret::new("");
    let hub = letopis_hub::serve::chat::build_for_serve(loaded)
        .await
        .unwrap();
    hub.deps
        .chat
        .send(Outbound::text(ChannelRef("slack:1".to_string()), "hello"))
        .await
        .unwrap();

    // `[web]` only: the app platform joins the router — a message to the app's channel
    // is accepted and stored, `slack:1` is still refused, so dropping
    // `with_app_platform` in `serve/chat.rs` fails this case.
    let Some(f) = fixture("[web]\nlisten = \"127.0.0.1:0\"\n").await else {
        return;
    };
    let mut loaded = load(&f.path).await.unwrap();
    loaded.config.discord.token = Secret::new("");
    let hub = letopis_hub::serve::chat::build_for_serve(loaded)
        .await
        .unwrap();
    hub.deps
        .chat
        .send(Outbound::text(
            ChannelRef("app:owner".to_string()),
            "hello from the fix",
        ))
        .await
        .unwrap();
    let rows = f.store.app_messages_recent("app:owner", 10).await.unwrap();
    assert_eq!(rows.len(), 1, "the message is stored in the outbox");
    assert_eq!(rows[0].text, "hello from the fix");
    assert_eq!(rows[0].direction, AppDirection::Out);
    let err = hub
        .deps
        .chat
        .send(Outbound::text(ChannelRef("slack:1".to_string()), "hello"))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("no chat platform serves"), "{err}");
}

/// The sections `value` holds as the map the loader carries.
fn sections_of(value: serde_json::Value) -> Map<String, Value> {
    serde_json::from_value(value).unwrap()
}

/// A hub over the fixture's load, with the refresh untouched.
async fn hub_over(f: &Fixture) -> letopis_hub::Hub {
    letopis_hub::Hub::build_from(
        load(&f.path).await.unwrap(),
        std::sync::Arc::new(letopis_hub::NullChat),
    )
    .await
    .unwrap()
}

/// the loader carries the sections it built from — the
/// stored overlay on a normal load.
#[tokio::test]
async fn loaded_sections_carry_the_stored_overlay() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    assert_eq!(
        loaded.sections,
        sections_of(json!({"schedule": {"morning": "07:00"}}))
    );
}

/// on the fallback the loader carries the last good
/// overlay it built from — never the broken one.
#[tokio::test]
async fn loaded_sections_carry_the_last_good_on_fallback() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    load(&f.path).await.unwrap();
    set(&f.store, "schedule", json!({"morning": "25:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    assert!(loaded.report.fallback.is_some(), "the fallback ran");
    assert_eq!(
        loaded.sections,
        sections_of(json!({"schedule": {"morning": "07:00"}}))
    );
}

/// the hub built from the load carries the same loaded
/// sections.
#[tokio::test]
async fn the_hub_carries_the_loaded_sections() {
    let Some(f) = fixture("").await else { return };
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    let loaded = load(&f.path).await.unwrap();
    let expected = loaded.sections.clone();
    let hub = hub_over(&f).await;
    assert_eq!(hub.loaded_sections, expected);
}

/// the count answers over the real wiring — zero while
/// nothing changed, one after a stored change.
#[tokio::test]
async fn the_count_answers_over_the_web_state() {
    let Some(f) = fixture("").await else { return };
    let hub = hub_over(&f).await;
    let state = letopis_hub::web::state(&hub).unwrap();
    assert_eq!(state.admin.pending_settings_changes().await.unwrap(), 0);
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    assert_eq!(state.admin.pending_settings_changes().await.unwrap(), 1);
}

/// applying clears it — the hub built again on the same
/// store loads what is stored now, so nothing waits after the restart the apply
/// asked for.
#[tokio::test]
async fn applying_clears_it() {
    let Some(f) = fixture("").await else { return };
    let hub = hub_over(&f).await;
    let state = letopis_hub::web::state(&hub).unwrap();
    set(&f.store, "schedule", json!({"morning": "07:00"})).await;
    assert_eq!(state.admin.pending_settings_changes().await.unwrap(), 1);
    assert!(matches!(
        state.admin.apply_settings().await.unwrap(),
        AdminReply::Done(_)
    ));
    let again = hub_over(&f).await;
    let state_again = letopis_hub::web::state(&again).unwrap();
    assert_eq!(
        state_again.admin.pending_settings_changes().await.unwrap(),
        0
    );
}
