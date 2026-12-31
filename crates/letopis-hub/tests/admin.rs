//! The hub's admin port: status over the engine's `StatusReader`, the settings
//! sections and the change log over the settings admin — all over the memory store, so no
//! database is needed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use letopis_core::admin::{
    AdminReply, ChangeKind, DiffLine, JobRun, PluginApprovalState, ProviderView, SecretName,
};
use letopis_core::api_client::{ApiCall, ApiClient, Scope, default_scopes, token_hash};
use letopis_core::capture::FileRef;
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::StoreError;
use letopis_core::error::{ChatError, FetchError, FileError, ModelError};
use letopis_core::ids::ApiClientId;
use letopis_core::job::{JobKind, NewJob};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus, TranscribeHint};
use letopis_core::ports::{
    AdminPort, ApiClientRepo, ChatGateway, Clock, FileStore, JobQueue, KvStore, Models,
    PageFetcher, PluginApproval, PluginApprovalRepo, SecretRepo, SettingsRepo, Transcriber,
};
use letopis_core::settings::{SealedSecret, SettingsChange};
use letopis_core::web_page::Page;
use letopis_engine::deps::Deps;
use letopis_engine::status::StatusReader;
use letopis_hub::SimClock;
use letopis_hub::admin::HubAdmin;
use letopis_hub::clients::add_client;
use letopis_hub::plugins::admin as plugin_admin;
use letopis_hub::plugins::{approval_digest, find_plugin, last_job_key};
use letopis_hub::settings::SettingsReport;
use letopis_hub::settings_admin::HubSettingsAdmin;
use letopis_hub::settings_ops::SettingsCtx;
use letopis_hub::settings_status::SettingsStatus;
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use uuid::Uuid;

/// Every port the admin tests never reach.
struct Unused;

#[async_trait]
impl FileStore for Unused {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("unused".into()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("unused".into()))
    }
}

#[async_trait]
impl Transcriber for Unused {
    async fn transcribe(
        &self,
        _: &[u8],
        _: &str,
        _: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Err(ModelError::Call("unused".into()))
    }
}

#[async_trait]
impl PageFetcher for Unused {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("unused {url}"),
        })
    }
}

#[async_trait]
impl ChatGateway for Unused {
    async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn respond(&self, _: &InteractionRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
    async fn acknowledge(&self, _: &InteractionRef) -> Result<(), ChatError> {
        Err(ChatError::Refused("unused".into()))
    }
}

fn deps(store: Arc<MemoryStore>, clock: Arc<FakeClock>) -> Deps {
    Deps {
        store,
        files: Arc::new(Unused),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(Unused),
        fetcher: Arc::new(Unused),
        clock,
        chat: Arc::new(Unused),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}

/// The admin over a memory store and a config file holding `text`, with the
/// monthly budget in USD — required, never wired later.
fn admin(store: Arc<MemoryStore>, dir: &TempDir, text: &str, monthly_usd: f64) -> HubAdmin {
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, text).unwrap();
    let settings = Arc::new(HubSettingsAdmin::new(
        store,
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let reader = StatusReader::new(
        deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
        Vec::new(),
    );
    HubAdmin::new(settings, reader, monthly_usd)
}

const FILE: &str = "[general]\ntime_zone = \"UTC\"\n";

/// A configuration with no `[budget]` section: the default of
/// $20 is the budget in force.
const NO_BUDGET_KEY: &str = r#"
[general]
time_zone = "UTC"
data_dir = "/data"

[database]
url = "postgres://letopis@db/letopis"

[discord]
token = "tok"
owner_id = 42

[providers.local]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
local = true
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[schedule]
morning = "08:30"
evening_review = "19:00"

[roles]
quick_pass = ["local"]
check = ["local"]
chat = ["local"]
vision = ["local"]
tidy = ["local"]
"#;

fn at(minutes: i64) -> Timestamp {
    let base = "2026-12-19T10:00:00Z".parse::<Timestamp>().unwrap();
    base + SignedDuration::from_mins(minutes)
}

/// `monthly_budget_usd` answers the budget in
/// force — what the caller (the serving wiring) passed in: the configuration's
/// `[budget] monthly_usd`, the default of $20 when the configuration holds no
/// `[budget]` key. Required, never wired later.
#[tokio::test]
async fn monthly_budget_usd_answers_the_value_in_force() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let wired = admin(store.clone(), &dir, FILE, 35.5);
    assert_eq!(wired.monthly_budget_usd().await.unwrap(), 35.5);
    let config = letopis_config::load_str(NO_BUDGET_KEY, &BTreeMap::new()).unwrap();
    let defaulted = admin(store.clone(), &dir, FILE, config.budget.monthly_usd);
    assert_eq!(defaulted.monthly_budget_usd().await.unwrap(), 20.0);
    assert_eq!(
        admin(store, &dir, FILE, 7.5)
            .monthly_budget_usd()
            .await
            .unwrap(),
        7.5
    );
}

/// Set, unset and undo map to the change kinds, newest first.
#[tokio::test]
async fn history_view_maps_set_unset_and_undo() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FILE, 20.0);
    let set = store
        .set_section(
            "general",
            Some(json!({"time_zone": "Europe/Sofia"})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let unset = store
        .set_section("general", None, "owner", at(1))
        .await
        .unwrap();
    let undo = store.undo_setting(unset.id, "owner", at(2)).await.unwrap();
    let history = admin.settings_history(10).await.unwrap();
    let sections: Vec<&str> = history.iter().map(|c| c.section.as_str()).collect();
    assert_eq!(sections, ["general", "general", "general"]);
    assert_eq!(
        history[0].kind,
        letopis_core::admin::ChangeKind::UndoOf {
            short_id: short(&unset.id),
        }
    );
    assert_eq!(history[1].kind, letopis_core::admin::ChangeKind::Unset);
    assert_eq!(history[2].kind, letopis_core::admin::ChangeKind::Set);
    assert_eq!(history[2].id, set.id.simple().to_string());
    assert_eq!(undo.by, "owner");
}

/// The last 8 hex characters of a uuid, as the hub's `short` computes them.
fn short(id: &uuid::Uuid) -> String {
    let hex = id.simple().to_string();
    hex[hex.len() - 8..].to_string()
}

/// The history is newest first and limited.
#[tokio::test]
async fn history_is_newest_first_and_limited() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FILE, 20.0);
    for (i, section) in ["general", "schedule", "vault"].iter().enumerate() {
        store
            .set_section(section, Some(json!({"x": i})), "owner", at(i as i64))
            .await
            .unwrap();
    }
    let history = admin.settings_history(2).await.unwrap();
    let sections: Vec<&str> = history.iter().map(|c| c.section.as_str()).collect();
    assert_eq!(sections, ["vault", "schedule"]);
}

/// The history view never carries values: a stored `after` with `hunter2` does not
/// appear, and the JSON has no `before`/`after` key.
#[tokio::test]
async fn history_view_never_carries_values() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FILE, 20.0);
    store
        .set_section(
            "answer",
            Some(json!({"note": "hunter2 is the password"})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    let text = serde_json::to_string(&history).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    let json: serde_json::Value = serde_json::to_value(&history[0]).unwrap();
    let fields = json.as_object().unwrap();
    assert!(!fields.contains_key("before"), "{text}");
    assert!(!fields.contains_key("after"), "{text}");
}

/// The status is the reader's view: one failed job shows in `jobs.failed`.
#[tokio::test]
async fn hub_admin_status_returns_the_view() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let id = store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: json!({}),
            run_at: clock.now(),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap()
        .expect("the job is enqueued");
    store
        .fail(id, "the backend said no", clock.now(), None)
        .await
        .unwrap();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, FILE).unwrap();
    let settings = Arc::new(HubSettingsAdmin::new(
        store.clone(),
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let admin = HubAdmin::new(
        settings,
        StatusReader::new(deps(store, clock), Vec::new()),
        20.0,
    );
    let status = admin.status().await.unwrap();
    assert_eq!(status.jobs.failed.len(), 1);
    assert_eq!(status.jobs.failed[0].error, "the backend said no");
}

/// the web's status answers the sources' web lines —
/// the restart sentence, never the apply command — while the chat's reader
/// keeps its command byte for byte; the admin over the reader answers the web
/// lines, the page's path.
#[tokio::test]
async fn the_web_status_answers_the_web_lines() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let started = clock
        .now()
        .checked_sub(SignedDuration::from_secs(60))
        .unwrap();
    store
        .set_section(
            "schedule",
            Some(json!({"morning": "07:00"})),
            "test",
            clock.now(),
        )
        .await
        .unwrap();
    let source = Arc::new(SettingsStatus::new(
        SettingsReport {
            db_sections: Vec::new(),
            fallback: None,
        },
        store.clone(),
        started,
    ));
    let reader = StatusReader::new(deps(store, clock), vec![source]);
    let web = reader.read_web().await.unwrap();
    assert!(
        web.notes
            .iter()
            .any(|l| { l == "settings changed since start; they take effect after a restart" }),
        "{:?}",
        web.notes
    );
    assert!(
        !web.notes.iter().any(|l| l.contains("settings apply")),
        "{:?}",
        web.notes
    );
    let chat = reader.read().await.unwrap();
    assert!(
        chat.notes
            .iter()
            .any(|l| l.contains("changed since start — /settings apply")),
        "{:?}",
        chat.notes
    );
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, FILE).unwrap();
    let settings = Arc::new(HubSettingsAdmin::new(
        Arc::new(MemoryStore::new()),
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let admin = HubAdmin::new(settings, reader, 20.0);
    let status = admin.status().await.unwrap();
    assert!(
        status
            .notes
            .iter()
            .any(|l| l.contains("they take effect after a restart")),
        "{:?}",
        status.notes
    );
}

/// The sections and the history read the config file fresh: a rewrite between calls
/// is seen by the next call.
#[tokio::test]
async fn hub_admin_sections_and_history_read_the_config_file_fresh() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FILE, 20.0);
    let sections = admin.sections().await.unwrap();
    let zone = sections
        .iter()
        .flat_map(|s| s.keys.iter())
        .find(|k| k.path == "general.time_zone")
        .expect("the file's time_zone");
    assert_eq!(zone.value, "UTC");
    std::fs::write(
        dir.path().join("letopis.toml"),
        "[general]\ntime_zone = \"Europe/Sofia\"\n",
    )
    .unwrap();
    let sections = admin.sections().await.unwrap();
    let zone = sections
        .iter()
        .flat_map(|s| s.keys.iter())
        .find(|k| k.path == "general.time_zone")
        .expect("the rewritten time_zone");
    assert_eq!(zone.value, "Europe/Sofia");
    store
        .set_section(
            "schedule",
            Some(json!({"morning": "08:30"})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].section, "schedule");
}

/// A missing config file is an admin error that never names the file's contents.
#[tokio::test]
async fn a_missing_config_file_is_an_admin_error() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("missing.toml");
    let settings = Arc::new(HubSettingsAdmin::new(
        store,
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let admin = HubAdmin::new(
        settings,
        StatusReader::new(
            deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
            Vec::new(),
        ),
        20.0,
    );
    let err = admin.sections().await.unwrap_err();
    assert!(err.0.contains("cannot read the config file"), "{err}");
    let err = admin.settings_history(10).await.unwrap_err();
    assert!(err.0.contains("cannot read the config file"), "{err}");
}

/// A config file the settings commands can load whole: the same text
/// `tests/settings_ops.rs` proves loads, with one untrusted provider for the guard.
const FULL_FILE: &str = r#"
[general]
time_zone = "UTC"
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

/// A file the settings commands can load whole with three providers:
/// a trusted local one, an untrusted cloud one and a ghost that only the file
/// knows (the status never lists it).
const PROVIDERS_FILE: &str = r#"
[general]
time_zone = "UTC"
data_dir = "/data"

[database]
url = "postgres://x/y"

[discord]
token = "literal-token"
owner_id = 42

[providers.home]
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
model = "llama3"
local = true
trusted = true
vision = true

[providers.cloud]
kind = "openai"
base_url = "https://api.example.com/v1"
model = "gpt-x"
vision = true

[providers.ghost]
kind = "openai"
base_url = "http://ghost.invalid/v1"
model = "g"
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["home"]
check = ["home"]
chat = ["home"]
vision = ["home"]
tidy = ["home"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#;

/// `set_setting` writes through `settings_ops::set` with `by = "web"`: the change
/// shows in the history with that name, and the reply is the web's text —
/// the restart sentence, never a CLI command.
#[tokio::test]
async fn set_setting_writes_a_change_logged_by_web() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("a plain value is accepted: {reply:?}");
    };
    let text = done.text;
    assert!(text.contains("Saved general.time_zone"), "{text}");
    assert!(text.contains("It takes effect after a restart"), "{text}");
    assert!(!text.contains("letopis settings apply"), "{text}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
    assert_eq!(history[0].section, "general");
    assert_eq!(history[0].kind, letopis_core::admin::ChangeKind::Set);
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, "general");
}

/// The settings writes answer their change log row's id —
/// `set`, an unset of a stored key and `plugin_set_enabled` each answer the
/// id of the newest `settings_history()` row, and an unset that wrote
/// nothing (a file-only key) carries `None`.
#[tokio::test]
async fn the_settings_writes_answer_their_change_row_id() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let set = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    let AdminReply::Done(done) = set else {
        panic!("the set goes through: {set:?}");
    };
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(
        done.change,
        Some(Uuid::parse_str(&history[0].id).unwrap()),
        "the reply carries the history row's id"
    );
    let unset = admin.unset_setting("general.time_zone").await.unwrap();
    let AdminReply::Done(done) = unset else {
        panic!("the unset goes through: {unset:?}");
    };
    // The web's words: the restart sentence, never a CLI command.
    assert!(
        done.text.contains("It takes effect after a restart"),
        "{}",
        done.text
    );
    assert!(!done.text.contains("settings apply"), "{}", done.text);
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(
        done.change,
        Some(Uuid::parse_str(&history[0].id).unwrap()),
        "the unset answers the newest row's id"
    );
    // A file-only key: nothing is written, so no row and no id.
    let file_only = admin.unset_setting("general.time_zone").await.unwrap();
    let AdminReply::Done(done) = file_only else {
        panic!("a file-only key is a done reply: {file_only:?}");
    };
    assert_eq!(done.change, None, "nothing was written");
    // The plugin switch answers its own newest row too.
    let root = plugin_root(&dir);
    let plugins_admin = admin_plugins(store, &dir, &plugins_file(&root));
    let switched = plugins_admin
        .plugin_set_enabled("alpha", false)
        .await
        .unwrap();
    let AdminReply::Done(done) = switched else {
        panic!("the disable goes through: {switched:?}");
    };
    // The plugin switch answers in the web's words too.
    assert!(
        done.text.contains("It takes effect after a restart"),
        "{}",
        done.text
    );
    assert!(!done.text.contains("settings apply"), "{}", done.text);
    let history = plugins_admin.settings_history(10).await.unwrap();
    assert_eq!(
        done.change,
        Some(Uuid::parse_str(&history[0].id).unwrap()),
        "the switch answers the newest row's id"
    );
}

/// The web's messages say what happened, not the command
/// line's text: `Saved {path}`, `Removed the saved value of {path}`,
/// `Undone`, `{provider} is now trusted` / `… is no longer trusted` — each
/// over its usual tail, and none holds a change id.
#[tokio::test]
async fn the_web_words_say_what_happened_and_hold_no_change_id() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let set = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    let AdminReply::Done(set) = set else {
        panic!("the set goes through: {set:?}");
    };
    assert_eq!(
        set.text,
        "Saved general.time_zone. It takes effect after a restart."
    );
    let unset = admin.unset_setting("general.time_zone").await.unwrap();
    let AdminReply::Done(unset) = unset else {
        panic!("the unset goes through: {unset:?}");
    };
    assert_eq!(
        unset.text,
        "Removed the saved value of general.time_zone. It takes effect after a restart."
    );
    // The undo of a fresh set: the word `Undone`, no id.
    let set = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    let AdminReply::Done(set) = set else {
        panic!("the set goes through: {set:?}");
    };
    let history = admin.settings_history(10).await.unwrap();
    let undo = admin.undo_setting(&history[0].id).await.unwrap();
    let AdminReply::Done(undo) = undo else {
        panic!("the undo goes through: {undo:?}");
    };
    assert_eq!(undo, "Undone. It takes effect after a restart.");
    // The trust pair: the provider's name over the restart sentence, no id.
    let trusted = admin.trust_provider("qwen", true).await.unwrap();
    let AdminReply::Done(trusted) = trusted else {
        panic!("the trust goes through: {trusted:?}");
    };
    assert_eq!(
        trusted,
        "qwen is now trusted. It takes effect after a restart."
    );
    let untrusted = admin.untrust_provider("qwen").await.unwrap();
    let AdminReply::Done(untrusted) = untrusted else {
        panic!("the untrust goes through: {untrusted:?}");
    };
    assert_eq!(
        untrusted,
        "qwen is no longer trusted. It takes effect after a restart."
    );
    for text in [set.text, unset.text, undo, trusted, untrusted] {
        assert!(!text.contains("(change"), "{text}");
    }
}

/// A literal in a secret field is refused: the reply names the path, never the
/// literal, and nothing is stored.
#[tokio::test]
async fn a_literal_in_a_secret_field_is_refused_and_the_value_is_nowhere() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("providers.qwen.api_key", "sk-live-never-log-me")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("a literal in a secret field is refused: {reply:?}");
    };
    assert!(text.contains("providers.qwen.api_key"), "{text}");
    assert!(!text.contains("sk-live-never-log-me"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// A whole-section path and a bootstrap key are refused replies: the port answers
/// `Refused`, the command line's words, and nothing is stored.
#[tokio::test]
async fn a_whole_section_path_and_a_bootstrap_key_are_refused_replies() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let whole = admin.set_setting("general", "x").await.unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = whole else {
        panic!("a whole section is refused: {whole:?}");
    };
    assert!(text.contains("whole section"), "{text}");
    let bootstrap = admin
        .set_setting("database.url", "postgres://other/y")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = bootstrap else {
        panic!("a bootstrap key is refused: {bootstrap:?}");
    };
    assert!(text.contains("bootstrap key"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// The trust guard refuses a change that newly trusts a provider, with the
/// web's message: `Refused`, never written.
#[tokio::test]
async fn the_trust_guard_refuses_newly_trusting_a_provider_as_a_refused_reply() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("providers.qwen.trusted", "true")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("the trust guard refuses: {reply:?}");
    };
    assert!(
        text.contains("trust it on the AI connections page"),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// `unset_setting` removes a stored key: the reply is the command line's text and
/// the section is gone from the store.
#[tokio::test]
async fn unset_setting_removes_a_stored_key() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    let reply = admin.unset_setting("general.time_zone").await.unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("a stored key is unset: {reply:?}");
    };
    let text = done.text;
    assert!(
        text.contains("Removed the saved value of general.time_zone"),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].kind, letopis_core::admin::ChangeKind::Unset);
    assert_eq!(history[0].by, "web");
}

/// The collector page's write: one client's whole object as an
/// inline TOML table through `set_value` — one change logged by `web` in the
/// `collector` section — and `unset_value` takes it back out. A table the
/// layered config refuses (folders on with no paths) is a refused reply and
/// stores nothing.
#[tokio::test]
async fn set_value_takes_an_inline_table_for_a_collector_client() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting(
            "collector.laptop",
            "{ firefox = { enabled = true, exclude_hosts = ['bank.bg'] }, \
             folders = { enabled = true, paths = ['~/notes'] } }",
        )
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("a whole client object is written: {reply:?}");
    };
    let text = done.text;
    assert!(text.contains("Saved collector.laptop"), "{text}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
    assert_eq!(history[0].section, "collector");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].0, "collector");
    // A table the layered config refuses: the reply names the key, nothing is stored.
    let refused = admin
        .set_setting("collector.laptop", "{ folders = { enabled = true } }")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = refused else {
        panic!("folders without paths is refused: {refused:?}");
    };
    assert!(text.contains("paths"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    // `unset_value` takes the client's object out.
    let reply = admin.unset_setting("collector.laptop").await.unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("the client's section is removed: {reply:?}");
    };
    let text = done.text;
    assert!(
        text.contains("Removed the saved value of collector.laptop"),
        "{text}"
    );
    assert!(store.settings_all().await.unwrap().is_empty());
}

/// Unsetting a key that is only in the file is a `Done` reply with the command
/// line's note, not an error.
#[tokio::test]
async fn unset_of_a_file_only_key_is_a_done_reply_with_the_note() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin.unset_setting("general.time_zone").await.unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("a file-only key is a done reply: {reply:?}");
    };
    let text = done.text;
    assert!(
        text.contains("only in the file; nothing to unset"),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// A store whose reads fail: the fault for test 13 (MemoryStore has no failure hook
/// of its own). Both `set_setting` and `unset_setting` read the store first, so both
/// meet the failure. Every other method delegates.
struct FailingStore {
    inner: Arc<MemoryStore>,
}

#[async_trait]
impl SettingsRepo for FailingStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        Err(StoreError::Backend("the store is down".into()))
    }
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.inner.set_section(section, value, by, at).await
    }
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        self.inner.settings_history(limit).await
    }
    async fn settings_change(&self, id: uuid::Uuid) -> Result<Option<SettingsChange>, StoreError> {
        self.inner.settings_change(id).await
    }
    async fn undo_setting(
        &self,
        id: uuid::Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.inner.undo_setting(id, by, at).await
    }
}

#[async_trait]
impl SecretRepo for FailingStore {
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError> {
        self.inner.put_secret(secret).await
    }
    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        self.inner.secret(name).await
    }
    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        self.inner.secrets().await
    }
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.inner.delete_secret(name).await
    }
}

#[async_trait]
impl KvStore for FailingStore {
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

/// A store failure is an admin error, not a refusal: the page's generic failure
/// path, never a `Refused` sentence.
#[tokio::test]
async fn a_store_failure_is_an_admin_error() {
    let inner = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, FULL_FILE).unwrap();
    let store: Arc<dyn letopis_hub::settings_ops::SettingsStore> = Arc::new(FailingStore { inner });
    let settings = Arc::new(HubSettingsAdmin::new(
        store,
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let admin = HubAdmin::new(
        settings,
        StatusReader::new(
            deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
            Vec::new(),
        ),
        20.0,
    );
    let err = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap_err();
    assert!(err.0.contains("store backend"), "{err}");
    let err = admin.unset_setting("general.time_zone").await.unwrap_err();
    assert!(err.0.contains("store backend"), "{err}");
}

/// A padded plugin-enable path is refused: `parse_path`
/// trims every segment, so the web's raw-path check is bypassed — the source
/// refuses on the result. The plugin stays off and the history unchanged.
#[tokio::test]
async fn a_padded_plugin_enabled_path_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    for path in ["plugins.x.enabled ", "plugins. x.enabled"] {
        let reply = admin.set_setting(path, "true").await.unwrap();
        let letopis_core::admin::AdminReply::Refused(text) = reply else {
            panic!("{path:?} is refused: {reply:?}");
        };
        assert!(
            text.contains("Plugins are switched on or off on the plugins page."),
            "{text}"
        );
    }
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// A whole plugin table with `enabled` is refused: the two-segment path
/// passes the web's shape check, so the source refuses on the result.
#[tokio::test]
async fn a_plugin_table_with_enabled_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("plugins.x", "{enabled = true}")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("a plugin table with enabled is refused: {reply:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// Unsetting a plugin table — or its `enabled` key — that would change
/// `enabled` is refused: plugin `x` is stored enabled in the db layer, and
/// nothing is removed.
#[tokio::test]
async fn unsetting_a_plugin_table_that_changes_enabled_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let table = admin.unset_setting("plugins.x").await.unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = table else {
        panic!("unsetting the table is refused: {table:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let key = admin.unset_setting("plugins.x.enabled").await.unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = key else {
        panic!("unsetting the key is refused: {key:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].0, "plugins");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "owner");
}

/// The settings file for the plugin tests: `FULL_FILE` with a plugin the
/// file itself enables, appended.
fn plugin_file() -> String {
    format!("{FULL_FILE}\n[plugins.x]\nenabled = true\n")
}

/// Writing a table that keeps a file-enabled plugin enabled is accepted: the file's `[plugins.x] enabled = true` counts on both sides,
/// so `{enabled = true}` changes nothing effective and the write goes
/// through, logged by `web`.
#[tokio::test]
async fn writing_a_table_that_keeps_a_file_enabled_plugin_enabled_is_accepted() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, &plugin_file(), 20.0);
    let reply = admin
        .set_setting("plugins.x", "{enabled = true}")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("the table keeps the plugin enabled: {reply:?}");
    };
    let text = done.text;
    assert!(text.contains("Saved plugins.x"), "{text}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, "plugins");
}

/// Disabling a file-enabled plugin is still refused: the effective
/// set loses `x`, the guard fires and nothing is stored or logged.
#[tokio::test]
async fn disabling_a_file_enabled_plugin_is_still_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, &plugin_file(), 20.0);
    let reply = admin
        .set_setting("plugins.x", "{enabled = false}")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("disabling a file-enabled plugin is refused: {reply:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// A table for another plugin that enables it is refused while the
/// file-enabled one stays: the effective set grows from `{x}` to
/// `{x, y}`; nothing is stored.
#[tokio::test]
async fn enabling_another_plugin_is_refused_while_the_file_enabled_one_stays() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, &plugin_file(), 20.0);
    let reply = admin
        .set_setting("plugins.y", "{enabled = true}")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("enabling another plugin is refused: {reply:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// A file-enabled plugin that the stored settings disable cannot be enabled
/// again by unsetting that key from the generic page: the stored
/// `false` wins today, the file's `true` wins once the key is gone — the
/// guard sees the flip and refuses; the stored state is untouched.
#[tokio::test]
async fn unsetting_a_stored_disable_of_a_file_enabled_plugin_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"enabled": false}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let admin = admin(store.clone(), &dir, &plugin_file(), 20.0);
    let reply = admin.unset_setting("plugins.x.enabled").await.unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("unsetting the stored disable is refused: {reply:?}");
    };
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].0, "plugins");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "owner");
}

/// .3: a non-boolean `enabled` passes the plugins-page guard (it is
/// not `true`, so the effective set does not change) and the write's own
/// validation refuses it; nothing is stored or logged.
#[tokio::test]
async fn a_non_boolean_enabled_passes_the_guard_and_the_write_refuses_it() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("plugins.x", "{enabled = \"yes\"}")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Refused(text) = reply else {
        panic!("a non-boolean enabled is refused: {reply:?}");
    };
    assert!(text.contains("plugins.x.enabled"), "{text}");
    assert!(text.contains("must be true or false"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// Other plugin keys can still be set: `plugins.x.config.interval` is
/// written and logged by `web` — the guard only watches `enabled`. (A bare
/// `plugins.x.interval` is not a config key; `config` holds the plugin's
/// own table.)
#[tokio::test]
async fn other_plugin_keys_can_still_be_set() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin
        .set_setting("plugins.x.config.interval", "30")
        .await
        .unwrap();
    let letopis_core::admin::AdminReply::Done(done) = reply else {
        panic!("a non-enabled plugin key is written: {reply:?}");
    };
    let text = done.text;
    assert!(text.contains("Saved plugins.x.config.interval"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, "plugins");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
}

/// A store that rewrites the history's change ids: the ambiguous-
/// suffix refusal needs two changes ending with the same suffix, and
/// MemoryStore's random uuid v7 ids never collide. Every other method delegates.
struct RenamingStore {
    inner: Arc<MemoryStore>,
    ids: Vec<Uuid>,
}

#[async_trait]
impl SettingsRepo for RenamingStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        self.inner.settings_all().await
    }
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.inner.set_section(section, value, by, at).await
    }
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        let mut changes = self.inner.settings_history(limit).await?;
        for (change, id) in changes.iter_mut().zip(&self.ids) {
            change.id = *id;
        }
        Ok(changes)
    }
    async fn settings_change(&self, id: Uuid) -> Result<Option<SettingsChange>, StoreError> {
        self.inner.settings_change(id).await
    }
    async fn undo_setting(
        &self,
        id: Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.inner.undo_setting(id, by, at).await
    }
}

#[async_trait]
impl SecretRepo for RenamingStore {
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError> {
        self.inner.put_secret(secret).await
    }
    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        self.inner.secret(name).await
    }
    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        self.inner.secrets().await
    }
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.inner.delete_secret(name).await
    }
}

#[async_trait]
impl KvStore for RenamingStore {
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

/// The admin over `store` with a config file holding `text`.
fn admin_over(
    store: Arc<dyn letopis_hub::settings_ops::SettingsStore>,
    dir: &TempDir,
    text: &str,
) -> HubAdmin {
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, text).unwrap();
    let settings = Arc::new(HubSettingsAdmin::new(
        store,
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let reader = StatusReader::new(
        deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
        Vec::new(),
    );
    HubAdmin::new(settings, reader, 20.0)
}

/// `undo_setting` restores the section and logs the undo `by = "web"`: the
/// reply is the web's words — the restart sentence, never a CLI command — the stored section is back to its before, and
/// the history holds the undo of the change.
#[tokio::test]
async fn undo_setting_restores_and_logs_by_web() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let set = admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    assert!(matches!(set, AdminReply::Done(_)), "{set:?}");
    let history = admin.settings_history(10).await.unwrap();
    let id = history[0].id.clone();
    let reply = admin.undo_setting(&id).await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the undo goes through: {reply:?}");
    };
    assert!(text.contains("Undone"), "{text}");
    assert!(text.contains("It takes effect after a restart"), "{text}");
    assert!(!text.contains("letopis settings apply"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].by, "web");
    assert!(matches!(history[0].kind, ChangeKind::UndoOf { .. }));
    assert_eq!(history[1].kind, ChangeKind::Set);
}

/// The undo refusals are refused replies with the command line's words: a
/// short id, an unknown id and a section that changed since.
#[tokio::test]
async fn undo_setting_refusals_are_refused_replies() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let short = admin.undo_setting("abc").await.unwrap();
    let AdminReply::Refused(text) = short else {
        panic!("a short id is refused: {short:?}");
    };
    assert!(text.contains("give at least 6 characters"), "{text}");
    let unknown = admin.undo_setting("deadbeef").await.unwrap();
    let AdminReply::Refused(text) = unknown else {
        panic!("an unknown id is refused: {unknown:?}");
    };
    assert!(text.contains("no change ends with deadbeef"), "{text}");
    // The section changed since: set through the port, then overwrite the
    // section directly; the older change can no longer be undone.
    admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    store
        .set_section(
            "general",
            Some(json!({"time_zone": "America/New_York"})),
            "owner",
            at(1),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    let stale = admin.undo_setting(&history[1].id).await.unwrap();
    let AdminReply::Refused(text) = stale else {
        panic!("a stale change is refused: {stale:?}");
    };
    assert!(
        text.contains("section changed since; undo the newer change first"),
        "{text}"
    );
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].1, json!({"time_zone": "America/New_York"}));
}

/// An ambiguous suffix is a refused reply: two changes ending with the same
/// suffix (the renaming store fixes their ids) are named, nothing undone.
#[tokio::test]
async fn an_ambiguous_suffix_is_a_refused_reply() {
    let inner = Arc::new(MemoryStore::new());
    inner
        .set_section("general", Some(json!({"a": 1})), "owner", at(0))
        .await
        .unwrap();
    inner
        .set_section("schedule", Some(json!({"b": 2})), "owner", at(1))
        .await
        .unwrap();
    let dir = TempDir::new().unwrap();
    let store: Arc<dyn letopis_hub::settings_ops::SettingsStore> = Arc::new(RenamingStore {
        inner,
        ids: vec![
            Uuid::parse_str("111111111111111111111111deadbeef").unwrap(),
            Uuid::parse_str("222222222222222222222222deadbeef").unwrap(),
        ],
    });
    let admin = admin_over(store, &dir, FULL_FILE);
    let reply = admin.undo_setting("deadbeef").await.unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("the ambiguous suffix is refused: {reply:?}");
    };
    assert!(text.contains("matches several changes"), "{text}");
    assert_eq!(
        admin.settings_history(10).await.unwrap().len(),
        2,
        "nothing was undone"
    );
}

/// The diffs follow the history: the same changes, the same order, each
/// with its leaves as added, removed or changed.
#[tokio::test]
async fn diffs_follow_the_history_order() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    store
        .set_section(
            "general",
            Some(json!({"time_zone": "Europe/Sofia"})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    store
        .set_section("general", None, "owner", at(1))
        .await
        .unwrap();
    store
        .set_section(
            "schedule",
            Some(json!({"morning": "08:30"})),
            "owner",
            at(2),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    let diffs = admin.settings_diffs(10).await.unwrap();
    let history_ids: Vec<&str> = history.iter().map(|c| c.id.as_str()).collect();
    let diff_ids: Vec<&str> = diffs.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(diff_ids, history_ids);
    assert_eq!(
        diffs[0].lines,
        vec![DiffLine::Added {
            path: "schedule.morning".into(),
            value: "\"08:30\"".into(),
        }]
    );
    assert_eq!(
        diffs[1].lines,
        vec![DiffLine::Removed {
            path: "general.time_zone".into(),
            value: "\"Europe/Sofia\"".into(),
        }]
    );
    assert_eq!(
        diffs[2].lines,
        vec![DiffLine::Added {
            path: "general.time_zone".into(),
            value: "\"Europe/Sofia\"".into(),
        }]
    );
}

/// A literal in a secret field is hidden in the diff: both sides read
/// `<literal hidden>`, so a literal-to-literal change shows no line for it,
/// and the literals themselves never appear.
#[tokio::test]
async fn a_literal_in_a_secret_field_is_hidden_in_the_diff() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    store
        .set_section(
            "providers",
            Some(json!({"qwen": {"api_key": "sk-live-one"}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    store
        .set_section(
            "providers",
            Some(json!({"qwen": {"api_key": "sk-live-two"}})),
            "owner",
            at(1),
        )
        .await
        .unwrap();
    let diffs = admin.settings_diffs(10).await.unwrap();
    assert!(
        diffs[0].lines.is_empty(),
        "a literal-to-literal change shows no line: {:?}",
        diffs[0].lines
    );
    assert_eq!(
        diffs[1].lines,
        vec![DiffLine::Added {
            path: "providers.qwen.api_key".into(),
            value: "\"<literal hidden>\"".into(),
        }]
    );
    let text = serde_json::to_string(&diffs).unwrap();
    assert!(!text.contains("sk-live-one"), "{text}");
    assert!(!text.contains("sk-live-two"), "{text}");
}

/// The undo step-up is needed when the change adds, removes or flips a
/// plugin's `enabled` leaf — a set, a whole plugins section created, and an
/// undo of such a change.
#[tokio::test]
async fn undo_needs_stepup_is_true_when_the_change_adds_removes_or_flips_a_plugins_enabled_leaf() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    // A set of `plugins.x.enabled`: the diff adds the leaf.
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(
        admin.undo_needs_stepup(&history[0].id).await.unwrap(),
        AdminReply::Done(true)
    );
    // A flip: `enabled` true to false.
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"enabled": false}})),
            "owner",
            at(1),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(
        admin.undo_needs_stepup(&history[0].id).await.unwrap(),
        AdminReply::Done(true)
    );
    // A whole plugins section created: every leaf added, `enabled` included.
    store
        .set_section("plugins", None, "owner", at(2))
        .await
        .unwrap();
    store
        .set_section(
            "plugins",
            Some(json!({"y": {"enabled": true}})),
            "owner",
            at(3),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(
        admin.undo_needs_stepup(&history[0].id).await.unwrap(),
        AdminReply::Done(true)
    );
    // An undo of such a change: its own diff removes the leaf.
    let undone = store
        .undo_setting(Uuid::parse_str(&history[0].id).unwrap(), "owner", at(4))
        .await
        .unwrap();
    assert_eq!(
        admin
            .undo_needs_stepup(&undone.id.simple().to_string())
            .await
            .unwrap(),
        AdminReply::Done(true)
    );
}

/// The undo step-up is not needed for other changes: a nested `enabled`
/// under a plugin's `settings`, a provider's `enabled`, a plain budget key.
#[tokio::test]
async fn undo_needs_stepup_is_false_for_other_changes() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"settings": {"enabled": true}}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    store
        .set_section(
            "providers",
            Some(json!({"a": {"enabled": true}})),
            "owner",
            at(1),
        )
        .await
        .unwrap();
    store
        .set_section("budget", Some(json!({"monthly_usd": 30})), "owner", at(2))
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    for change in &history {
        assert_eq!(
            admin.undo_needs_stepup(&change.id).await.unwrap(),
            AdminReply::Done(false),
            "{}",
            change.section
        );
    }
}

/// The step-up lookup refuses like undo does: a short id, an unknown id and
/// an ambiguous suffix are refused replies, never an answer about the leaf.
#[tokio::test]
async fn undo_needs_stepup_refuses_like_undo_does() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let short = admin.undo_needs_stepup("abc").await.unwrap();
    let AdminReply::Refused(text) = short else {
        panic!("a short id is refused: {short:?}");
    };
    assert!(text.contains("give at least 6 characters"), "{text}");
    let unknown = admin.undo_needs_stepup("deadbeef").await.unwrap();
    let AdminReply::Refused(text) = unknown else {
        panic!("an unknown id is refused: {unknown:?}");
    };
    assert!(text.contains("no change ends with deadbeef"), "{text}");
    // The ambiguous suffix on the renaming store.
    let inner = Arc::new(MemoryStore::new());
    inner
        .set_section("general", Some(json!({"a": 1})), "owner", at(0))
        .await
        .unwrap();
    inner
        .set_section("schedule", Some(json!({"b": 2})), "owner", at(1))
        .await
        .unwrap();
    let store: Arc<dyn letopis_hub::settings_ops::SettingsStore> = Arc::new(RenamingStore {
        inner,
        ids: vec![
            Uuid::parse_str("111111111111111111111111deadbeef").unwrap(),
            Uuid::parse_str("222222222222222222222222deadbeef").unwrap(),
        ],
    });
    let admin = admin_over(store, &dir, FULL_FILE);
    let reply = admin.undo_needs_stepup("deadbeef").await.unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("the ambiguous suffix is refused: {reply:?}");
    };
    assert!(text.contains("matches several changes"), "{text}");
}

/// `apply_setting_requests_a_restart`: the port sets the kv flag
/// the running hub's watcher polls — the value is the clock's time — and the
/// reply is the command line's words.
#[tokio::test]
async fn apply_setting_requests_a_restart() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin.apply_settings().await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the restart is requested: {reply:?}");
    };
    assert!(text.contains("restart requested"), "{text}");
    let flag = store
        .kv_get(letopis_hub::settings_ops::RESTART_REQUESTED_KEY)
        .await
        .unwrap();
    let flag = flag.expect("the restart flag is set");
    assert!(
        flag.as_str()
            .and_then(|s| s.parse::<Timestamp>().ok())
            .is_some(),
        "the flag holds the clock's time: {flag}"
    );
}

/// The undo step-up fails closed when the diff cannot be built: a change whose `after` holds a JSON null no TOML
/// conversion accepts — here at `plugins.x.enabled` — asks for the step-up
/// even though its diff shows no lines.
#[tokio::test]
async fn undo_needs_stepup_fails_closed_when_the_diff_cannot_be_built() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    store
        .set_section(
            "plugins",
            Some(json!({"x": {"enabled": null}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(
        admin.undo_needs_stepup(&history[0].id).await.unwrap(),
        AdminReply::Done(true)
    );
}

/// A `Models` fake over canned provider states: `status()` hands them
/// out, and it never calls a model.
struct StatusedModels(Vec<ProviderStatus>);

#[async_trait]
impl Models for StatusedModels {
    async fn complete(&self, _: ModelRequest) -> Result<ModelResponse, ModelError> {
        Err(ModelError::Call(
            "the providers test does not call models".into(),
        ))
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        self.0.clone()
    }
}

/// `providers()` lists every provider of `status()` with its state, trust and
/// settings fields: `local`, `model`, `host`. A provider only in the settings
/// is not listed; the order follows `status()`.
#[tokio::test]
async fn providers_lists_state_trust_and_the_settings_fields() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let models = Arc::new(StatusedModels(vec![
        ProviderStatus {
            name: "home".into(),
            up: true,
            trusted: true,
            detail: None,
        },
        ProviderStatus {
            name: "cloud".into(),
            up: false,
            trusted: false,
            detail: Some("unreachable".into()),
        },
    ]));
    let admin = admin(store, &dir, PROVIDERS_FILE, 20.0).with_models(models);
    let views = admin.providers().await.unwrap();
    assert_eq!(
        views,
        vec![
            ProviderView {
                name: "home".into(),
                up: true,
                trusted: true,
                detail: None,
                local: true,
                host: Some("127.0.0.1:11434".into()),
                model: Some("llama3".into()),
            },
            ProviderView {
                name: "cloud".into(),
                up: false,
                trusted: false,
                detail: Some("unreachable".into()),
                local: false,
                host: Some("api.example.com".into()),
                model: Some("gpt-x".into()),
            },
        ]
    );
}

/// `trust_provider` without confirmation is a refused reply that writes and
/// logs nothing.
#[tokio::test]
async fn trust_without_confirmed_is_a_refused_reply_and_writes_nothing() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin.trust_provider("qwen", false).await.unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("trust without confirmation is refused: {reply:?}");
    };
    assert_eq!(text, "trusting needs confirmation");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    let history = admin.settings_history(10).await.unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// `trust_provider` with confirmation writes the trusted flag and logs the
/// change `by = "web"`; the reply is the web's words — the restart
/// sentence, never a CLI command.
#[tokio::test]
async fn trust_confirmed_writes_a_web_logged_change() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let reply = admin.trust_provider("qwen", true).await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the confirmed trust goes through: {reply:?}");
    };
    assert!(text.contains("qwen is now trusted"), "{text}");
    assert!(text.contains("It takes effect after a restart"), "{text}");
    assert!(!text.contains("settings apply"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].1, json!({"qwen": {"trusted": true}}));
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
    assert_eq!(history[0].section, "providers");
}

/// `untrust_provider` writes `false`, logged `by = "web"`; the reply is the
/// web's words — the restart sentence, never a CLI command.
#[tokio::test]
async fn untrust_writes_false() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    admin.trust_provider("qwen", true).await.unwrap();
    let reply = admin.untrust_provider("qwen").await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the untrust goes through: {reply:?}");
    };
    assert!(text.contains("no longer trusted"), "{text}");
    assert!(text.contains("It takes effect after a restart"), "{text}");
    assert!(!text.contains("settings apply"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].1, json!({"qwen": {"trusted": false}}));
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|change| change.by == "web"));
}

/// An unknown provider is a refused reply on both paths, nothing written.
#[tokio::test]
async fn an_unknown_provider_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    let trust = admin.trust_provider("nope", true).await.unwrap();
    let AdminReply::Refused(text) = trust else {
        panic!("an unknown provider is refused: {trust:?}");
    };
    assert!(text.contains("no provider named nope"), "{text}");
    let untrust = admin.untrust_provider("nope").await.unwrap();
    let AdminReply::Refused(text) = untrust else {
        panic!("an unknown provider is refused: {untrust:?}");
    };
    assert!(text.contains("no provider named nope"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// An already-trusted provider is a `Done` reply, and the second call writes
/// no further change.
#[tokio::test]
async fn already_trusted_is_a_done_reply() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    admin.trust_provider("qwen", true).await.unwrap();
    let reply = admin.trust_provider("qwen", true).await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("already trusted is a done reply: {reply:?}");
    };
    assert!(text.contains("already trusted"), "{text}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1, "the second call writes nothing");
}

/// A file with one provider that carries a secret reference and a base URL with
/// userinfo — the view must carry neither.
const SECRET_FILE: &str = r#"
[general]
time_zone = "UTC"
data_dir = "/data"

[database]
url = "postgres://x/y"

[discord]
token = "literal-token"
owner_id = 42

[providers.leaky]
kind = "openai"
api_key = "secret:k"
base_url = "https://u:p@h.example/v1"
model = "m"
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["leaky"]
check = ["leaky"]
chat = ["leaky"]
vision = ["leaky"]
tidy = ["leaky"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#;

/// The views never carry the API key or the userinfo of a URL: a provider
/// with `api_key = "secret:k"` and `base_url = "https://u:p@h.example/v1"`
/// serialises to a view with neither `secret:k`, `u:p` nor `p@` — the host
/// alone survives.
#[tokio::test]
async fn providers_never_carry_the_api_key_or_the_userinfo_of_a_url() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let models = Arc::new(StatusedModels(vec![ProviderStatus {
        name: "leaky".into(),
        up: true,
        trusted: false,
        detail: None,
    }]));
    let admin = admin(store, &dir, SECRET_FILE, 20.0).with_models(models);
    let views = admin.providers().await.unwrap();
    let text = serde_json::to_string(&views).unwrap();
    assert!(!text.contains("secret:k"), "{text}");
    assert!(!text.contains("u:p"), "{text}");
    assert!(!text.contains("p@"), "{text}");
    assert_eq!(views[0].host.as_deref(), Some("h.example"));
}

/// A file with providers whose base URLs carry a query and a fragment
/// (review): the view's host stops at the first `/`, `?` or `#`.
const QUERY_FILE: &str = r#"
[general]
time_zone = "UTC"
data_dir = "/data"

[database]
url = "postgres://x/y"

[discord]
token = "literal-token"
owner_id = 42

[providers.query]
kind = "openai"
base_url = "https://u:p@h.example?token=x/v1"
model = "m"
vision = true

[providers.frag]
kind = "openai"
base_url = "https://f.example#frag/v1"
model = "m"
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["query", "frag"]
check = ["query", "frag"]
chat = ["query", "frag"]
vision = ["query", "frag"]
tidy = ["query", "frag"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#;

/// The host of a base URL stops at the first `/`, `?` or `#`: `https://u:p@h.example?token=x/v1` shows
/// `h.example` — userinfo dropped, query and path cut — and
/// `https://f.example#frag/v1` shows `f.example`.
#[tokio::test]
async fn the_host_stops_at_the_first_slash_question_or_hash() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let models = Arc::new(StatusedModels(vec![
        ProviderStatus {
            name: "query".into(),
            up: true,
            trusted: false,
            detail: None,
        },
        ProviderStatus {
            name: "frag".into(),
            up: true,
            trusted: false,
            detail: None,
        },
    ]));
    let admin = admin(store, &dir, QUERY_FILE, 20.0).with_models(models);
    let views = admin.providers().await.unwrap();
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].host.as_deref(), Some("h.example"));
    assert_eq!(views[1].host.as_deref(), Some("f.example"));
}

/// Untrusting an already-untrusted provider is a no-op answering "already
/// not trusted", like the client trust: the
/// second untrust writes no further `false` change.
#[tokio::test]
async fn an_already_untrusted_provider_is_a_no_op() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin(store.clone(), &dir, FULL_FILE, 20.0);
    admin.trust_provider("qwen", true).await.unwrap();
    admin.untrust_provider("qwen").await.unwrap();
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 2, "trust then untrust: {history:?}");
    let reply = admin.untrust_provider("qwen").await.unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("already not trusted is a done reply: {reply:?}");
    };
    assert!(text.contains("already not trusted"), "{text}");
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 2, "the no-op writes nothing: {history:?}");
}

/// The admin over `store` with the client methods wired: the same
/// settings admin and status reader, plus the store and a fixed clock.
fn admin_clients(store: Arc<MemoryStore>) -> HubAdmin {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, FILE).unwrap();
    let settings = Arc::new(HubSettingsAdmin::new(
        store.clone(),
        path,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let reader = StatusReader::new(
        deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
        Vec::new(),
    );
    HubAdmin::new(settings, reader, 20.0).with_clients(
        store,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    )
}

/// A client with a fixed name, scopes and created time, for the direct-store tests.
fn client_at(name: &str, created: Timestamp) -> ApiClient {
    ApiClient {
        id: ApiClientId::new(),
        name: name.to_string(),
        trusted: false,
        scopes: default_scopes(),
        created_at: created,
        revoked_at: None,
    }
}

/// `clients()` lists live and revoked clients newest first, with the time of
/// the latest call.
#[tokio::test]
async fn clients_lists_live_and_revoked_newest_first_with_last_call() {
    let store = Arc::new(MemoryStore::new());
    let old = client_at("old", at(0));
    let fresh = client_at("new", at(5));
    store
        .add_api_client(&old, &token_hash("lt_old"))
        .await
        .unwrap();
    store
        .add_api_client(&fresh, &token_hash("lt_new"))
        .await
        .unwrap();
    store
        .record_api_call(&ApiCall {
            client: old.id,
            at: at(1),
            endpoint: "/search".into(),
            status: 200,
            results: 1,
        })
        .await
        .unwrap();
    assert!(store.revoke_api_client("old", at(2)).await.unwrap());
    let views = admin_clients(store).clients().await.unwrap();
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].name, "new");
    assert_eq!(views[0].revoked_at, None);
    assert_eq!(views[0].last_call, None);
    assert_eq!(views[1].name, "old");
    assert_eq!(views[1].revoked_at, Some(at(2)));
    assert_eq!(views[1].last_call, Some(at(1)));
    assert!(!views[1].trusted);
    assert_eq!(
        views[0]
            .scopes
            .iter()
            .map(Scope::to_string)
            .collect::<Vec<_>>(),
        ["read", "write"]
    );
}

/// `add_client` answers the token once; the `{:?}` of the reply and of the
/// token redact it, `expose()` has it, and the store keeps only the hash.
#[tokio::test]
async fn add_client_returns_the_token_once_and_debug_redacts_it() {
    let store = Arc::new(MemoryStore::new());
    let admin = admin_clients(store.clone());
    let reply = admin
        .add_client("hermes", true, &default_scopes())
        .await
        .unwrap();
    let AdminReply::Done(token) = &reply else {
        panic!("the add goes through: {reply:?}");
    };
    assert_eq!(token.name, "hermes");
    let exposed = token.expose().to_string();
    assert!(
        exposed.starts_with("lt_") && exposed.len() == 67,
        "{exposed}"
    );
    let printed = format!("{reply:?} {token:?}");
    assert!(!printed.contains(&exposed), "{printed}");
    assert!(printed.contains("<redacted>"), "{printed}");
    let clients = store.api_clients().await.unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].name, "hermes");
    assert!(clients[0].trusted);
}

/// A taken name, a bad name and no scopes are refused replies with the inner
/// text — no `conflict:`, `database:` or `invalid …` prefix.
#[tokio::test]
async fn a_taken_name_a_bad_name_and_no_scopes_are_refused_replies_without_prefixes() {
    let store = Arc::new(MemoryStore::new());
    let admin = admin_clients(store.clone());
    admin
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    let taken = admin
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    let AdminReply::Refused(text) = taken else {
        panic!("a taken name is refused: {taken:?}");
    };
    assert_eq!(text, "a client named hermes already exists");
    let bad = admin
        .add_client("Bad Name", false, &default_scopes())
        .await
        .unwrap();
    let AdminReply::Refused(text) = bad else {
        panic!("a bad name is refused: {bad:?}");
    };
    assert_eq!(text, "invalid client name: only a-z, 0-9 and - are allowed");
    let none = admin
        .add_client("x", false, &BTreeSet::new())
        .await
        .unwrap();
    let AdminReply::Refused(text) = none else {
        panic!("no scopes is refused: {none:?}");
    };
    assert_eq!(
        text,
        "invalid scopes: a client needs at least one scope (to stop one, revoke it)"
    );
    assert_eq!(store.api_clients().await.unwrap().len(), 1);
}

/// `change_client_scopes` answers the new set; an empty result and an unknown
/// client are refusals.
#[tokio::test]
async fn change_scopes_refuses_an_empty_result_and_returns_the_new_set() {
    let store = Arc::new(MemoryStore::new());
    let admin = admin_clients(store.clone());
    admin
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    let empty = admin
        .change_client_scopes("hermes", &[], &[Scope::Read, Scope::Write])
        .await
        .unwrap();
    let AdminReply::Refused(text) = empty else {
        panic!("an empty result is refused: {empty:?}");
    };
    assert_eq!(
        text,
        "invalid scopes: a client needs at least one scope (to stop one, revoke it)"
    );
    let changed = admin
        .change_client_scopes(
            "hermes",
            &["collect".parse::<Scope>().unwrap()],
            &["write".parse::<Scope>().unwrap()],
        )
        .await
        .unwrap();
    let AdminReply::Done(scopes) = changed else {
        panic!("the new set comes back: {changed:?}");
    };
    assert_eq!(
        scopes.iter().map(Scope::to_string).collect::<Vec<_>>(),
        ["collect", "read"]
    );
    let unknown = admin
        .change_client_scopes("nope", &["read".parse::<Scope>().unwrap()], &[])
        .await
        .unwrap();
    let AdminReply::Refused(text) = unknown else {
        panic!("an unknown client is refused: {unknown:?}");
    };
    assert_eq!(text, "no live client named nope");
}

/// `set_client_trusted` reports changed and unchanged, and maps an unknown
/// client to a refusal.
#[tokio::test]
async fn set_client_trusted_reports_changed_and_unchanged_and_maps_unknown() {
    let store = Arc::new(MemoryStore::new());
    let admin = admin_clients(store.clone());
    admin
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    let on = admin.set_client_trusted("hermes", true).await.unwrap();
    let AdminReply::Done(text) = on else {
        panic!("the trust goes through: {on:?}");
    };
    assert_eq!(text, "hermes is now trusted");
    let again = admin.set_client_trusted("hermes", true).await.unwrap();
    let AdminReply::Done(text) = again else {
        panic!("already trusted is a done reply: {again:?}");
    };
    assert_eq!(text, "hermes is already trusted");
    let off = admin.set_client_trusted("hermes", false).await.unwrap();
    let AdminReply::Done(text) = off else {
        panic!("the untrust goes through: {off:?}");
    };
    assert_eq!(text, "hermes is no longer trusted");
    let off_again = admin.set_client_trusted("hermes", false).await.unwrap();
    let AdminReply::Done(text) = off_again else {
        panic!("already not trusted is a done reply: {off_again:?}");
    };
    assert_eq!(text, "hermes is already not trusted");
    let unknown = admin.set_client_trusted("nope", true).await.unwrap();
    let AdminReply::Refused(text) = unknown else {
        panic!("an unknown client is refused: {unknown:?}");
    };
    assert_eq!(text, "no live client named nope");
    let hermes = store
        .api_clients()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.name == "hermes")
        .expect("the client");
    assert!(!hermes.trusted);
}

/// `revoke_client` maps `true` to `Done("revoked <name>")` and `false` to the
/// "nothing revoked" refusal.
#[tokio::test]
async fn revoke_maps_true_and_false() {
    let store = Arc::new(MemoryStore::new());
    let admin = admin_clients(store.clone());
    admin
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    let yes = admin.revoke_client("hermes").await.unwrap();
    let AdminReply::Done(text) = yes else {
        panic!("the revoke goes through: {yes:?}");
    };
    assert_eq!(text, "revoked hermes");
    let no = admin.revoke_client("hermes").await.unwrap();
    let AdminReply::Refused(text) = no else {
        panic!("an already revoked client is refused: {no:?}");
    };
    assert_eq!(text, "nothing revoked: no live client named hermes");
    let unknown = admin.revoke_client("nope").await.unwrap();
    let AdminReply::Refused(text) = unknown else {
        panic!("an unknown client is refused: {unknown:?}");
    };
    assert_eq!(text, "nothing revoked: no live client named nope");
}

/// `plugin_names()` lists only the usable plugins of `plugins.dir` — the
/// discovered ones whose name parses as a `plugin:<name>` scope — sorted; an
/// unset dir is an empty list, not an error. A manifest that is
/// not TOML and a refused name are skipped at discovery, not only filtered
/// from the list.
#[tokio::test]
async fn plugin_names_lists_usable_plugins_only() {
    let root = TempDir::new().unwrap();
    let plugins_root = root.path().join("plugins");
    let good = plugins_root.join("alpha");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::write(
        good.join("plugin.toml"),
        "name = \"alpha\"\nversion = \"0.1.0\"\ndescription = \"test\"\nprotocol = 1\ncommand = [\"bin\"]\nsecrets = []\n",
    )
    .unwrap();
    std::fs::write(good.join("bin"), b"#!/bin/sh\nexit 0\n").unwrap();
    // A broken one: a directory with no manifest is skipped by discovery.
    std::fs::create_dir_all(plugins_root.join("broken")).unwrap();
    // a manifest that is not TOML and a manifest whose name the
    // rule refuses (uppercase, so only the name can refuse it) are skipped too.
    let garbage = plugins_root.join("garbage");
    std::fs::create_dir_all(&garbage).unwrap();
    std::fs::write(garbage.join("plugin.toml"), "this is not toml {{{\n").unwrap();
    let alpha2 = plugins_root.join("Alpha2");
    std::fs::create_dir_all(&alpha2).unwrap();
    std::fs::write(
        alpha2.join("plugin.toml"),
        "name = \"Alpha2\"\nversion = \"0.1.0\"\ndescription = \"test\"\nprotocol = 1\ncommand = [\"bin\"]\nsecrets = []\n",
    )
    .unwrap();
    std::fs::write(alpha2.join("bin"), b"#!/bin/sh\nexit 0\n").unwrap();
    let text = format!(
        "[general]\ntime_zone = \"UTC\"\n\n[plugins]\ndir = \"{}\"\n",
        plugins_root.display()
    );
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let plugins_admin = admin(store.clone(), &dir, &text, 20.0).with_clients(
        store,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    );
    assert_eq!(plugins_admin.plugin_names().await.unwrap(), ["alpha"]);
    // The skips happen at discovery, before the scope filter of the list could
    // hide them: alpha is the only plugin found, every other directory skipped.
    let discovered = letopis_hub::plugins::discover_all(&plugins_root);
    let found: Vec<String> = discovered
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .map(|found| found.name.clone())
        .collect();
    assert_eq!(found, ["alpha"]);
    let skipped: BTreeSet<String> = discovered
        .iter()
        .filter_map(|r| r.as_ref().err())
        .map(|skipped| skipped.name.clone())
        .collect();
    assert_eq!(
        skipped,
        BTreeSet::from([
            "Alpha2".to_string(),
            "broken".to_string(),
            "garbage".to_string()
        ])
    );
    // An unset dir: the empty list, not an error.
    let plain = Arc::new(MemoryStore::new());
    let plain_dir = TempDir::new().unwrap();
    let plain_admin = admin(plain.clone(), &plain_dir, FILE, 20.0).with_clients(
        plain,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    );
    assert!(plain_admin.plugin_names().await.unwrap().is_empty());
}

/// The log lines a test captures, behind one lock.
#[derive(Default, Clone)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Records every event's fields as `name=value` into the buffer: always
/// interested, no filter ("always" cannot be hidden).
struct FieldSubscriber(LogBuffer);

impl tracing::subscriber::Subscriber for FieldSubscriber {
    fn register_callsite(&self, _: &tracing::Metadata<'_>) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::always()
    }
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(0)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = String::new();
        event.record(&mut FieldsInto(&mut text));
        let mut buffer = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        buffer.extend_from_slice(text.as_bytes());
        buffer.push(b'\n');
    }
}

/// Copies every field's value into a string as `name=value`, space separated.
struct FieldsInto<'a>(&'a mut String);

impl tracing::field::Visit for FieldsInto<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        let _ = write!(self.0, "{}={value:?}", field.name());
    }
}

/// Runs `body` on its own thread under an always-interested subscriber with a
/// keeper dispatch, and returns the captured lines.
fn capture_logs(body: impl FnOnce() + Send + 'static) -> String {
    let handle = std::thread::spawn(move || {
        let buffer = LogBuffer::default();
        let subscriber = FieldSubscriber(buffer.clone());
        let keeper = tracing::Dispatch::new(FieldSubscriber(LogBuffer::default()));
        tracing::subscriber::with_default(subscriber, body);
        drop(keeper);
        String::from_utf8_lossy(&buffer.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .to_string()
    });
    handle.join().expect("the capture thread ran")
}

/// `add_client` logs the name and never the token.
#[test]
fn add_logs_the_name_and_never_the_token() {
    let logs = capture_logs(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let store = Arc::new(MemoryStore::new());
            let admin = admin_clients(store);
            let reply = admin
                .add_client("hermes", false, &default_scopes())
                .await
                .unwrap();
            let AdminReply::Done(token) = reply else {
                panic!("the add goes through: {reply:?}");
            };
            assert!(token.expose().starts_with("lt_"));
        })
    });
    assert!(logs.contains("client added"), "{logs}");
    assert!(logs.contains("client=\"hermes\""), "{logs}");
    assert!(!logs.contains("lt_"), "{logs}");
}

/// `revoke_client` logs the name.
#[test]
fn revoke_logs_the_name() {
    let logs = capture_logs(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let store = Arc::new(MemoryStore::new());
            add_client(&*store, &clock(), "hermes", false, &default_scopes())
                .await
                .unwrap();
            let admin = admin_clients(store);
            let reply = admin.revoke_client("hermes").await.unwrap();
            assert!(matches!(reply, AdminReply::Done(_)), "{reply:?}");
        })
    });
    assert!(logs.contains("client revoked"), "{logs}");
    assert!(logs.contains("client=\"hermes\""), "{logs}");
}

/// The fixed clock of the log tests' direct `add_client` call.
fn clock() -> SimClock {
    SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap())
}

/// The admin with the plugins/secrets parts wired: the same store plays
/// the settings and the approvals role, the config file lives in `dir`, over a
/// fixed clock.
fn admin_plugins(store: Arc<MemoryStore>, dir: &TempDir, text: &str) -> HubAdmin {
    let path = dir.path().join("letopis.toml");
    std::fs::write(&path, text).unwrap();
    let clock: Arc<SimClock> = Arc::new(SimClock::at(
        TimeZone::UTC,
        "2026-12-19T10:00:00Z".parse().unwrap(),
    ));
    let settings = Arc::new(HubSettingsAdmin::new(
        store.clone(),
        path.clone(),
        BTreeMap::new(),
        None,
        clock.clone(),
    ));
    let reader = StatusReader::new(
        deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
        Vec::new(),
    );
    HubAdmin::new(settings, reader, 20.0).with_plugins(store.clone(), store, path, clock)
}

/// `secret_names` lists the stored secrets' names and dates, sorted by name
/// as the store lists them, and carries nothing else: the nonce and
/// the ciphertext never reach the view — `SecretName` has no field for them,
/// and the JSON holds no `nonce` or `ciphertext` key.
#[tokio::test]
async fn secret_names_lists_names_and_dates_and_no_value() {
    let store = Arc::new(MemoryStore::new());
    for name in ["beta", "alpha"] {
        store
            .put_secret(&SealedSecret {
                name: name.to_string(),
                nonce: vec![1, 2, 3],
                ciphertext: vec![9, 8, 7],
                created_at: at(0),
                updated_at: at(5),
            })
            .await
            .unwrap();
    }
    let dir = TempDir::new().unwrap();
    let admin = admin_plugins(store, &dir, FILE);
    let names = admin.secret_names().await.unwrap();
    assert_eq!(
        names,
        vec![
            SecretName {
                name: "alpha".into(),
                created_at: at(0),
                updated_at: at(5),
            },
            SecretName {
                name: "beta".into(),
                created_at: at(0),
                updated_at: at(5),
            },
        ]
    );
    let json = serde_json::to_string(&names).unwrap();
    assert!(!json.contains("nonce"), "{json}");
    assert!(!json.contains("ciphertext"), "{json}");
}

/// A plugin directory holding one usable plugin (`alpha`: version, two secrets,
/// one network host, one job) and one broken directory (`broken`: no manifest).
fn plugin_root(dir: &TempDir) -> std::path::PathBuf {
    let root = dir.path().join("plugins");
    let alpha = root.join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(
        alpha.join("plugin.toml"),
        "name = \"alpha\"\nversion = \"0.1.0\"\ndescription = \"test\"\nprotocol = 1\ncommand = [\"bin\"]\nsecrets = [\"stored_one\", \"missing_one\"]\nnetwork = [\"api.example.com\"]\n[[jobs]]\nname = \"sync\"\nevery_minutes = 15\ndescription = \"sync\"\n",
    )
    .unwrap();
    std::fs::write(alpha.join("bin"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::create_dir_all(root.join("broken")).unwrap();
    root
}

/// The CLI `list` text is pinned whole ahead of any refactor: name, version, enabled, approval label, the secrets with
/// their marks, the network host, the job's last run, then the skipped
/// directory. A refactor of `approval_label` must keep it byte-identical.
#[tokio::test]
async fn list_text_is_unchanged_by_the_refactor() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    store
        .set_section(
            "plugins",
            Some(json!({"alpha": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    store
        .put_secret(&SealedSecret {
            name: "stored_one".into(),
            nonce: vec![1],
            ciphertext: vec![2],
            created_at: at(0),
            updated_at: at(0),
        })
        .await
        .unwrap();
    store
        .kv_set(
            &last_job_key("alpha", "sync"),
            &json!({"at": "2026-12-19T09:00:00Z", "ok": true, "summary": "done"}),
        )
        .await
        .unwrap();
    let found = find_plugin(&root, "alpha").unwrap();
    let digest = approval_digest(&found).await.unwrap();
    store
        .put_plugin_approval(&PluginApproval {
            name: "alpha".into(),
            sha256: digest,
            approved_at: at(0),
        })
        .await
        .unwrap();
    let file = format!(
        "[general]\ntime_zone = \"UTC\"\n\n[plugins]\ndir = {:?}\n",
        root
    );
    let clock = SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap());
    let ctx = SettingsCtx {
        store: &*store,
        file_text: &file,
        env: &BTreeMap::new(),
        key: None,
        clock: &clock,
    };
    let text = plugin_admin::list(&ctx, &*store).await.unwrap();
    assert_eq!(
        text,
        "alpha 0.1.0  enabled  approved\n  secrets: stored_one ✓, missing_one ✗\n  network: api.example.com\n  job sync every 15 min: last ok 2026-12-19 09:00Z\nbroken: skipped: cannot read plugin.toml: entity not found\n"
    );
}

/// The state the views tests share: `alpha` enabled through the stored
/// settings, `stored_one` sealed, the job's last run ok and the approval
/// matching the files on disk; `broken` stays a plain directory.
async fn seed_plugin_state(store: &Arc<MemoryStore>, root: &std::path::Path) {
    store
        .set_section(
            "plugins",
            Some(json!({"alpha": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    store
        .put_secret(&SealedSecret {
            name: "stored_one".into(),
            nonce: vec![1],
            ciphertext: vec![2],
            created_at: at(0),
            updated_at: at(0),
        })
        .await
        .unwrap();
    store
        .kv_set(
            &last_job_key("alpha", "sync"),
            &json!({"at": "2026-12-19T09:00:00Z", "ok": true, "summary": "done"}),
        )
        .await
        .unwrap();
    let found = find_plugin(root, "alpha").unwrap();
    let digest = approval_digest(&found).await.unwrap();
    store
        .put_plugin_approval(&PluginApproval {
            name: "alpha".into(),
            sha256: digest,
            approved_at: at(0),
        })
        .await
        .unwrap();
}

/// `plugins()` maps every fact into the views: name, version,
/// enabled, the approval state, the declared secrets in manifest order with
/// whether each is stored, the network hosts, the job's last run as a
/// `JobRun`, and the skipped directory as a `problem` entry with
/// nothing else.
#[tokio::test]
async fn plugins_view_maps_approval_secrets_jobs_and_problems() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    seed_plugin_state(&store, &root).await;
    let file = format!(
        "[general]\ntime_zone = \"UTC\"\n\n[plugins]\ndir = {:?}\n",
        root
    );
    let admin = admin_plugins(store, &dir, &file);
    let views = admin.plugins().await.unwrap();
    assert_eq!(views.len(), 2, "{views:?}");
    let alpha = &views[0];
    assert_eq!(alpha.name, "alpha");
    assert_eq!(alpha.version.as_deref(), Some("0.1.0"));
    assert!(alpha.enabled);
    assert_eq!(alpha.approval, PluginApprovalState::Approved);
    assert_eq!(
        alpha.secrets,
        vec![
            ("stored_one".to_string(), true),
            ("missing_one".to_string(), false),
        ]
    );
    assert_eq!(alpha.network, ["api.example.com"]);
    assert_eq!(alpha.jobs.len(), 1);
    assert_eq!(alpha.jobs[0].name, "sync");
    assert_eq!(alpha.jobs[0].every_minutes, 15);
    assert_eq!(
        alpha.jobs[0].last,
        Some(JobRun {
            ok: true,
            at: at(-60),
        })
    );
    assert_eq!(alpha.problem, None);
    let broken = &views[1];
    assert_eq!(broken.name, "broken");
    assert_eq!(broken.version, None);
    assert!(!broken.enabled);
    assert_eq!(broken.approval, PluginApprovalState::NotApproved);
    assert!(broken.secrets.is_empty());
    assert!(broken.network.is_empty());
    assert!(broken.jobs.is_empty());
    assert_eq!(
        broken.problem.as_deref(),
        Some("skipped: cannot read plugin.toml: entity not found")
    );
}

/// A stored run whose `at` does not parse is `None`: the pages
/// show no run they cannot place in time. The command line's `list` keeps
/// its own text and is untouched.
#[tokio::test]
async fn a_stored_run_with_an_unparseable_time_is_none() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    seed_plugin_state(&store, &root).await;
    store
        .kv_set(
            &last_job_key("alpha", "sync"),
            &json!({"at": "not a time", "ok": true, "summary": "done"}),
        )
        .await
        .unwrap();
    let file = format!(
        "[general]\ntime_zone = \"UTC\"\n\n[plugins]\ndir = {:?}\n",
        root
    );
    let admin = admin_plugins(store, &dir, &file);
    let views = admin.plugins().await.unwrap();
    assert_eq!(views[0].jobs[0].last, None, "{:?}", views[0].jobs[0]);
}

/// A plugin whose program changed after its approval reads `Changed`: one byte appended to the program is enough.
#[tokio::test]
async fn a_changed_plugin_reads_changed() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    seed_plugin_state(&store, &root).await;
    let program = root.join("alpha/bin");
    let mut bytes = std::fs::read(&program).unwrap();
    bytes.push(0);
    std::fs::write(&program, bytes).unwrap();
    let file = format!(
        "[general]\ntime_zone = \"UTC\"\n\n[plugins]\ndir = {:?}\n",
        root
    );
    let admin = admin_plugins(store, &dir, &file);
    let views = admin.plugins().await.unwrap();
    assert_eq!(views[0].approval, PluginApprovalState::Changed);
}

/// Only an unset `plugins.dir` is an empty list: a config
/// that does not parse is an error — the page answers its normal 500 and
/// the cause goes to the log, never an empty list pretending nothing is
/// configured.
#[tokio::test]
async fn an_unset_dir_is_empty_but_a_bad_config_is_an_error() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin_plugins(store, &dir, FILE);
    assert!(admin.plugins().await.unwrap().is_empty());
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin_plugins(store, &dir, "[general\nbroken = =");
    let err = admin.plugins().await.unwrap_err();
    assert!(err.0.contains("config"), "{err}");
}

/// The config file the plugin-action tests run over: the settings file the
/// write tests load whole, with `plugins.dir` at `root`.
fn plugins_file(root: &std::path::Path) -> String {
    format!("{FULL_FILE}\n[plugins]\ndir = {:?}\n", root)
}

/// `plugin_preview` returns the declared fields and the digest:
/// the manifest's name, version, description and sensitive flag, its
/// secrets and network in order, the job, tool and command names, the
/// program path's display text and the digest of the files on disk now.
#[tokio::test]
async fn preview_returns_the_declared_fields_and_the_digest() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store, &dir, &plugins_file(&root));
    let reply = admin.plugin_preview("alpha").await.unwrap();
    let AdminReply::Done(preview) = reply else {
        panic!("the preview comes back: {reply:?}");
    };
    assert_eq!(preview.name, "alpha");
    assert_eq!(preview.version, "0.1.0");
    assert_eq!(preview.description, "test");
    assert!(!preview.sensitive);
    assert_eq!(preview.secrets, ["stored_one", "missing_one"]);
    assert_eq!(preview.network, ["api.example.com"]);
    assert!(preview.tools.is_empty());
    assert!(preview.commands.is_empty());
    let found = find_plugin(&root, "alpha").unwrap();
    assert_eq!(preview.program, found.program.display().to_string());
    assert_eq!(preview.digest, approval_digest(&found).await.unwrap());
}

/// The preview carries the whole command and the job intervals: two arguments, one containing a space, come back as
/// separate argv items, and the job with its interval — the review shows
/// what the program will run with, not only its path.
#[tokio::test]
async fn preview_carries_the_whole_command_and_the_job_interval() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("plugins");
    let plugin = root.join("args");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.toml"),
        "name = \"args\"\nversion = \"0.1.0\"\ndescription = \"test\"\nprotocol = 1\ncommand = [\"bin\", \"--flag with space\"]\n[[jobs]]\nname = \"sync\"\nevery_minutes = 45\ndescription = \"sync\"\n",
    )
    .unwrap();
    std::fs::write(plugin.join("bin"), b"#!/bin/sh\nexit 0\n").unwrap();
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin_plugins(store, &dir, &plugins_file(&root));
    let AdminReply::Done(preview) = admin.plugin_preview("args").await.unwrap() else {
        panic!("the preview comes back");
    };
    assert_eq!(preview.command, ["bin", "--flag with space"]);
    assert_eq!(preview.jobs.len(), 1);
    assert_eq!(preview.jobs[0].name, "sync");
    assert_eq!(preview.jobs[0].every_minutes, 45);
    assert_eq!(preview.jobs[0].last, None);
}

/// `plugin_approve` with the previewed digest stores exactly that digest
/// at the clock's time, and answers the web's approved line.
#[tokio::test]
async fn approve_stores_exactly_the_given_digest() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let AdminReply::Done(preview) = admin.plugin_preview("alpha").await.unwrap() else {
        panic!("the preview comes back");
    };
    let reply = admin
        .plugin_approve("alpha", &preview.digest)
        .await
        .unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the approval goes through: {reply:?}");
    };
    // The web's words: no digest, no CLI command —
    // the restart sentence, and the enable nudge when the plugin is off; the
    // fixture's plugin is disabled.
    assert_eq!(
        text, "approved alpha; turn it on and restart to start it",
        "{text}"
    );
    assert!(!text.contains(&preview.digest), "{text}");
    let approval = store
        .plugin_approval("alpha")
        .await
        .unwrap()
        .expect("the approval is stored");
    assert_eq!(approval.sha256, preview.digest);
    assert_eq!(approval.approved_at, at(0));
}

/// An already-enabled plugin's approval has no enable nudge: the text says only that it starts after a restart.
#[tokio::test]
async fn approve_of_an_enabled_plugin_has_no_enable_nudge() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    store
        .set_section(
            "plugins",
            Some(json!({"alpha": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let AdminReply::Done(preview) = admin.plugin_preview("alpha").await.unwrap() else {
        panic!("the preview comes back");
    };
    let reply = admin
        .plugin_approve("alpha", &preview.digest)
        .await
        .unwrap();
    let AdminReply::Done(text) = reply else {
        panic!("the approval goes through: {reply:?}");
    };
    assert_eq!(text, "approved alpha; it starts after a restart", "{text}");
    assert!(!text.contains(&preview.digest), "{text}");
}

/// A plugin whose files changed between the review and the approval is
/// refused and stores nothing (the builder review's decision):
/// one byte of the program is enough.
#[tokio::test]
async fn approve_with_a_changed_plugin_is_refused_and_stores_nothing() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let AdminReply::Done(preview) = admin.plugin_preview("alpha").await.unwrap() else {
        panic!("the preview comes back");
    };
    let program = root.join("alpha/bin");
    let mut bytes = std::fs::read(&program).unwrap();
    bytes.push(0);
    std::fs::write(&program, bytes).unwrap();
    let reply = admin
        .plugin_approve("alpha", &preview.digest)
        .await
        .unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("the changed plugin is refused: {reply:?}");
    };
    assert!(
        text.contains("the plugin's files changed since you reviewed them; review it again"),
        "{text}"
    );
    assert!(
        store.plugin_approval("alpha").await.unwrap().is_none(),
        "nothing is stored"
    );
}

/// `plugin_approve` of an unusable plugin is a refusal with the
/// `find_plugin` reason, and nothing is stored.
#[tokio::test]
async fn approve_of_an_unusable_plugin_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let reply = admin
        .plugin_approve("broken", &"0".repeat(64))
        .await
        .unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("an unusable plugin is refused: {reply:?}");
    };
    assert!(text.contains("broken"), "{text}");
    assert!(
        store.plugin_approval("broken").await.unwrap().is_none(),
        "nothing is stored"
    );
}

/// `plugin_approve` logs the name and the digest when it goes through —
/// the approval is not a settings change, so this is its one log line: the hash, never the manifest text.
#[test]
fn approve_logs_the_name_and_digest() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store, &dir, &plugins_file(&root));
    // The preview computes the digest outside the capture: it logs nothing.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let AdminReply::Done(preview) = runtime.block_on(admin.plugin_preview("alpha")).unwrap() else {
        panic!("the preview comes back");
    };
    let digest = preview.digest.clone();
    let expected = digest.clone();
    let logs = capture_logs(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let reply = admin.plugin_approve("alpha", &digest).await.unwrap();
            assert!(matches!(reply, AdminReply::Done(_)), "{reply:?}");
        })
    });
    assert!(logs.contains("plugin approved from the web"), "{logs}");
    assert!(logs.contains("plugin=alpha"), "{logs}");
    assert!(logs.contains(&format!("digest={expected}")), "{logs}");
}

/// `plugin_set_enabled` writes the `enabled` leaf logged `by = "web"`: the stored section holds the flag and the history names the
/// web; the reply is the command line's text.
#[tokio::test]
async fn set_enabled_writes_a_web_logged_setting() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let reply = admin.plugin_set_enabled("alpha", true).await.unwrap();
    let AdminReply::Done(done) = reply else {
        panic!("the enable goes through: {reply:?}");
    };
    let text = done.text;
    assert!(text.contains("Saved plugins.alpha.enabled"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, "plugins");
    assert_eq!(stored[0].1, json!({"alpha": {"enabled": true}}));
    let history = admin.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "web");
    assert_eq!(history[0].section, "plugins");
}

/// Enabling an unusable plugin is a refusal with the `find_plugin`
/// reason, and nothing is stored.
#[tokio::test]
async fn set_enabled_of_an_unusable_plugin_is_refused() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    let reply = admin.plugin_set_enabled("broken", true).await.unwrap();
    let AdminReply::Refused(text) = reply else {
        panic!("enabling an unusable plugin is refused: {reply:?}");
    };
    assert!(text.contains("broken"), "{text}");
    let stored = store.settings_all().await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
}

/// An enabled plugin that has become unusable can still be disabled: its view carries the stored `enabled` so
/// the page offers the Disable button, and the hub accepts the disable —
/// it only narrows what runs.
#[tokio::test]
async fn disabling_a_plugin_that_cannot_be_read_is_accepted() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    store
        .set_section(
            "plugins",
            Some(json!({"alpha": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    let admin = admin_plugins(store.clone(), &dir, &plugins_file(&root));
    // The manifest goes away: `alpha` is now unusable.
    std::fs::remove_file(root.join("alpha/plugin.toml")).unwrap();
    let views = admin.plugins().await.unwrap();
    let alpha = views
        .iter()
        .find(|view| view.name == "alpha")
        .expect("alpha");
    assert!(alpha.problem.is_some(), "a problem entry: {alpha:?}");
    assert!(alpha.enabled, "the stored enabled shows: {alpha:?}");
    let reply = admin.plugin_set_enabled("alpha", false).await.unwrap();
    assert!(matches!(reply, AdminReply::Done(_)), "{reply:?}");
    let stored = store.settings_all().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].1, json!({"alpha": {"enabled": false}}));
}

/// The command line's `set_enabled` still logs `by = "cli"`:
/// the split into `set_enabled_by` keeps the CLI's name in the history.
#[tokio::test]
async fn the_cli_set_enabled_still_logs_cli() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let root = plugin_root(&dir);
    let file = plugins_file(&root);
    let clock = SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap());
    let ctx = SettingsCtx {
        store: &*store,
        file_text: &file,
        env: &BTreeMap::new(),
        key: None,
        clock: &clock,
    };
    let text = plugin_admin::set_enabled(&ctx, "alpha", false)
        .await
        .unwrap();
    assert!(text.contains("plugins.alpha.enabled"), "{text}");
    let history = store.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "cli");
}

/// The admin with `loaded` as the sections the hub built its configuration
/// from at start: the same admin over the same store and file, with
/// the loaded sections wired. The loader-to-bar path has its own tests over
/// real hubs in `tests/settings.rs`.
fn admin_with_loaded(
    store: Arc<MemoryStore>,
    dir: &TempDir,
    text: &str,
    loaded: Map<String, Value>,
) -> HubAdmin {
    admin(store, dir, text, 20.0).with_loaded_sections(loaded)
}

/// an undone change leaves nothing waiting — the hub loaded the
/// sections before the change; the change is set and then undone, so the
/// stored sections are back to what the hub loaded and no leaf differs.
#[tokio::test]
async fn an_undone_change_leaves_nothing_waiting() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let loaded = json!({"general": {"time_zone": "UTC"}})
        .as_object()
        .unwrap()
        .clone();
    // The store holds what the hub loaded: the change below is undone back to
    // it.
    store
        .set_section("general", Some(json!({"time_zone": "UTC"})), "owner", at(0))
        .await
        .unwrap();
    let admin = admin_with_loaded(store, &dir, FULL_FILE, loaded);
    assert_eq!(admin.pending_settings_changes().await.unwrap(), 0);
    admin
        .set_setting("general.time_zone", "Europe/Sofia")
        .await
        .unwrap();
    assert_eq!(admin.pending_settings_changes().await.unwrap(), 1);
    let history = admin.settings_history(10).await.unwrap();
    admin.undo_setting(&history[0].id).await.unwrap();
    assert_eq!(
        admin.pending_settings_changes().await.unwrap(),
        0,
        "the undone change counts as nothing"
    );
}

/// the collector section needs no restart — its leaves never count,
/// whatever the store holds against the hub's loaded map.
#[tokio::test]
async fn the_collector_section_needs_no_restart() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let admin = admin_with_loaded(store.clone(), &dir, FULL_FILE, Map::new());
    store
        .set_section(
            "collector",
            Some(json!({"laptop": {"enabled": true}})),
            "owner",
            at(0),
        )
        .await
        .unwrap();
    assert_eq!(
        admin.pending_settings_changes().await.unwrap(),
        0,
        "the collector section needs no restart"
    );
}

/// the count reads the store alone — a config file that
/// cannot be read never hides the number.
#[tokio::test]
async fn the_count_reads_the_store_alone() {
    let store = Arc::new(MemoryStore::new());
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no-such-file.toml");
    assert!(!missing.exists(), "the file stays unreadable");
    let settings = Arc::new(HubSettingsAdmin::new(
        store.clone(),
        missing,
        BTreeMap::new(),
        None,
        Arc::new(SimClock::at(
            TimeZone::UTC,
            "2026-12-19T10:00:00Z".parse().unwrap(),
        )),
    ));
    let reader = StatusReader::new(
        deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new())),
        Vec::new(),
    );
    let admin = HubAdmin::new(settings, reader, 20.0).with_loaded_sections(Map::new());
    store
        .set_section("general", Some(json!({"time_zone": "UTC"})), "owner", at(0))
        .await
        .unwrap();
    assert_eq!(
        admin.pending_settings_changes().await.unwrap(),
        1,
        "the store alone answers while the file stays unreadable"
    );
}
