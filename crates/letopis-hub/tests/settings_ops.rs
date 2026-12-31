//! The settings commands against the dev database. Skipped without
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
use jiff::Timestamp;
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

    async fn put(&self, section: &str, value: serde_json::Value) {
        self.store
            .set_section(section, Some(value), "test", self.clock_now())
            .await
            .unwrap();
    }

    fn clock_now(&self) -> Timestamp {
        use letopis_core::ports::Clock;
        self.clock.now()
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

#[tokio::test]
async fn list_marks_the_source_of_each_section() {
    let Some(f) = fixture(FILE).await else { return };
    f.put("schedule", json!({"morning": "07:00"})).await;
    f.put("search", json!({"backend": "x"})).await;
    let text = settings_ops::list(&f.ctx()).await.unwrap();
    let line = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(name))
            .unwrap()
            .to_string()
    };
    assert!(line("roles").ends_with("file"), "{text}");
    assert!(line("search").ends_with("db"), "{text}");
    assert!(line("schedule").ends_with("db+file"), "{text}");
    assert!(line("database").ends_with("file (bootstrap)"), "{text}");
}

#[tokio::test]
async fn get_shows_a_secret_reference_and_hides_a_literal() {
    let Some(f) = fixture(FILE).await else { return };
    let hidden = settings_ops::get(&f.ctx(), Some("discord.token"))
        .await
        .unwrap();
    assert!(!hidden.contains("literal-token"), "{hidden}");
    f.put("discord", json!({"token": "secret:discord_token"}))
        .await;
    let shown = settings_ops::get(&f.ctx(), Some("discord.token"))
        .await
        .unwrap();
    assert!(shown.contains("secret:discord_token"), "{shown}");
    assert!(shown.contains("[discord]"), "{shown}");
}

#[tokio::test]
async fn get_applies_the_overlay_and_leaves_out_the_bootstrap() {
    let Some(f) = fixture(FILE).await else { return };
    f.put("schedule", json!({"morning": "07:00"})).await;
    let one = settings_ops::get(&f.ctx(), Some("schedule.morning"))
        .await
        .unwrap();
    assert!(one.contains("07:00"), "{one}");
    let all = settings_ops::get(&f.ctx(), None).await.unwrap();
    assert!(
        all.contains("[schedule]") && all.contains("[roles]"),
        "{all}"
    );
    assert!(
        !all.contains("[database]") && !all.contains("postgres://"),
        "{all}"
    );
    assert!(!all.contains("literal-token"), "{all}");
    assert!(
        settings_ops::get(&f.ctx(), Some("database.url"))
            .await
            .is_err()
    );
    assert!(
        settings_ops::get(&f.ctx(), Some("schedule.nope"))
            .await
            .is_err()
    );
}

async fn history_len(f: &Fixture) -> usize {
    f.store.settings_history(100).await.unwrap().len()
}

#[tokio::test]
async fn set_writes_one_change() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::set(&f.ctx(), "schedule.morning", "07:00", "cli")
        .await
        .unwrap();
    assert!(text.starts_with("set schedule.morning (change "), "{text}");
    assert!(text.contains("letopis settings apply"), "{text}");
    let history = f.store.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].by, "cli");
    assert_eq!(history[0].after, Some(json!({"morning": "07:00"})));
    // A nested path creates the nested tables.
    settings_ops::set(&f.ctx(), "providers.qwen.model", "m2", "cli")
        .await
        .unwrap();
    let all = f.store.settings_all().await.unwrap();
    assert!(all.contains(&("providers".to_string(), json!({"qwen": {"model": "m2"}}))));
}

#[tokio::test]
async fn set_refuses_bad_values_without_writing() {
    let Some(f) = fixture(FILE).await else { return };
    let bad_time = settings_ops::set(&f.ctx(), "schedule.morning", "25:00", "cli").await;
    assert!(bad_time.is_err());
    let bootstrap = settings_ops::set(&f.ctx(), "database.url", "x", "cli").await;
    assert!(bootstrap.unwrap_err().to_string().contains("bootstrap"));
    let literal = settings_ops::set(&f.ctx(), "providers.qwen.api_key", "sk-x", "cli").await;
    let message = literal.unwrap_err().to_string();
    assert!(message.contains("reference"), "{message}");
    assert!(!message.contains("sk-x"), "{message}");
    assert!(
        settings_ops::set(&f.ctx(), "schedule", "1", "cli")
            .await
            .is_err()
    );
    assert_eq!(history_len(&f).await, 0);
    // A reference is fine, even to a secret that is not stored here.
    settings_ops::set(&f.ctx(), "providers.qwen.api_key", "secret:qwen_key", "cli")
        .await
        .unwrap();
}

/// when neither the stored state nor the config file loads, the trust
/// guard refuses the change ("cannot check trust") instead of comparing against
/// nothing; the file's `roles.tidy` names a provider that does not exist, so the
/// file alone does not load either.
#[tokio::test]
async fn a_change_is_refused_when_neither_stored_nor_file_settings_load() {
    let file = FILE.replace("tidy = [\"qwen\"]", "tidy = [\"ghost\"]");
    let Some(f) = fixture(&file).await else {
        return;
    };
    let err = settings_ops::set(&f.ctx(), "roles.tidy", "[\"qwen\"]", "cli")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("cannot check trust"), "{err}");
    // the error holds no value from the file (the
    // provider's name may stay).
    for value in [
        "literal-token",
        "postgres://x/y",
        "http://127.0.0.1:9/v1",
        "/data/vault",
        "Europe/Sofia",
    ] {
        assert!(!err.contains(value), "the error holds a file value: {err}");
    }
    assert_eq!(history_len(&f).await, 0);
}

#[tokio::test]
async fn collector_keys_are_validated_when_set() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::set(
        &f.ctx(),
        "collector.laptop.firefox.exclude_hosts",
        r#"["bank.bg"]"#,
        "test",
    )
    .await
    .unwrap();
    assert!(
        text.starts_with("set collector.laptop.firefox.exclude_hosts"),
        "{text}"
    );
    let history = settings_ops::history(&f.ctx(), 10).await.unwrap();
    assert!(history.contains("collector"), "{history}");
    // `root` is machine-local: refused at its path. Enabling folders without paths too.
    let refused = settings_ops::set(&f.ctx(), "collector.laptop.firefox.root", "x", "test")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("collector.laptop.firefox.root"),
        "{refused}"
    );
    // Enabling folders without paths: refused naming the `paths` key that is missing.
    let refused = settings_ops::set(&f.ctx(), "collector.laptop.folders.enabled", "true", "test")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("collector.laptop.folders.paths"),
        "{refused}"
    );
    // Undoing the one logged change restores the absence of the section.
    let id = f.store.settings_history(1).await.unwrap()[0]
        .id
        .simple()
        .to_string();
    let text = settings_ops::undo(
        &f.ctx(),
        &id[id.len() - 8..],
        "test",
        settings_ops::Surface::Cli,
    )
    .await
    .unwrap();
    assert!(text.starts_with("undid "), "{text}");
    assert!(
        !f.store
            .settings_all()
            .await
            .unwrap()
            .iter()
            .any(|(name, _)| name == "collector")
    );
}

/// the write's tail follows the section's name — a
/// `collector.` key ends with the next-run sentence and never with `settings
/// apply`, for `set` and for `unset`; another section keeps the apply hint.
#[tokio::test]
async fn the_write_tail_follows_the_section() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::set(&f.ctx(), "collector.laptop.firefox.enabled", "true", "test")
        .await
        .unwrap();
    assert!(
        text.contains("The collector picks this up on its next run."),
        "{text}"
    );
    assert!(!text.contains("settings apply"), "{text}");
    let text = settings_ops::unset(&f.ctx(), "collector.laptop.firefox.enabled", "test")
        .await
        .unwrap();
    assert!(
        text.contains("The collector picks this up on its next run."),
        "{text}"
    );
    assert!(!text.contains("settings apply"), "{text}");
    let text = settings_ops::set(&f.ctx(), "schedule.morning", "07:00", "test")
        .await
        .unwrap();
    assert!(text.contains("letopis settings apply"), "{text}");
    assert!(!text.contains("next run"), "{text}");
}

#[tokio::test]
async fn unset_removes_keys_and_then_the_row() {
    let Some(f) = fixture(FILE).await else { return };
    settings_ops::set(&f.ctx(), "schedule.morning", "07:00", "cli")
        .await
        .unwrap();
    settings_ops::set(&f.ctx(), "schedule.evening_review", "20:00", "cli")
        .await
        .unwrap();
    settings_ops::unset(&f.ctx(), "schedule.morning", "cli")
        .await
        .unwrap();
    assert_eq!(
        f.store.settings_all().await.unwrap(),
        vec![("schedule".to_string(), json!({"evening_review": "20:00"}))]
    );
    let text = settings_ops::unset(&f.ctx(), "schedule.evening_review", "cli")
        .await
        .unwrap();
    assert!(text.starts_with("unset schedule.evening_review"), "{text}");
    assert!(f.store.settings_all().await.unwrap().is_empty());
    let last = &f.store.settings_history(1).await.unwrap()[0];
    assert!(last.after.is_none());
}

#[tokio::test]
async fn unset_of_a_file_only_key_says_so() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::unset(&f.ctx(), "schedule.morning", "cli")
        .await
        .unwrap();
    assert!(
        text.contains("only in the file; nothing to unset"),
        "{text}"
    );
    let text = settings_ops::unset(&f.ctx(), "schedule.nope", "cli")
        .await
        .unwrap();
    assert!(text.contains("not stored"), "{text}");
    assert_eq!(history_len(&f).await, 0);
}

const EXAMPLE: &str = include_str!("../../../letopis.example.toml");

#[tokio::test]
async fn import_stores_each_section_once() {
    // The example's placeholder owner id (0) is not a valid config: the import checks the result.
    let example = EXAMPLE.replace("owner_id = 0 ", "owner_id = 42");
    let Some(f) = fixture(&example).await else {
        return;
    };
    let text = settings_ops::import(&f.ctx(), false, "import")
        .await
        .unwrap();
    assert!(text.contains("imported schedule"), "{text}");
    assert!(
        !text.contains("imported database") && !text.contains("imported secrets"),
        "{text}"
    );
    let stored = f.store.settings_all().await.unwrap();
    let names: Vec<&str> = stored.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names.contains(&"schedule") && names.contains(&"roles"),
        "{names:?}"
    );
    assert!(!names.contains(&"database"));
    // `general` keeps only the non-bootstrap keys.
    let general = &stored.iter().find(|(n, _)| n == "general").unwrap().1;
    assert!(general.get("data_dir").is_none() && general.get("time_zone").is_some());
    let first = history_len(&f).await;
    assert_eq!(first, stored.len());
    assert!(f.store.settings_history(1).await.unwrap()[0].by == "import");
    let again = settings_ops::import(&f.ctx(), false, "import")
        .await
        .unwrap();
    assert!(!again.contains("imported"), "{again}");
    assert!(
        again.contains("skipped schedule: already in the database"),
        "{again}"
    );
    assert_eq!(history_len(&f).await, first);
}

#[tokio::test]
async fn import_skips_a_section_with_a_literal_secret() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::import(&f.ctx(), false, "import")
        .await
        .unwrap();
    assert!(
        text.contains("skipped discord: discord.token holds a literal secret"),
        "{text}"
    );
    assert!(text.contains("letopis secret set"), "{text}");
    assert!(!text.contains("literal-token"), "{text}");
    let stored = f.store.settings_all().await.unwrap();
    assert!(!stored.iter().any(|(n, _)| n == "discord"));
    assert!(stored.iter().any(|(n, _)| n == "schedule"));
}

#[tokio::test]
async fn a_dry_run_import_writes_nothing() {
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::import(&f.ctx(), true, "import")
        .await
        .unwrap();
    assert!(text.contains("would import schedule"), "{text}");
    assert_eq!(history_len(&f).await, 0);
    assert!(f.store.settings_all().await.unwrap().is_empty());
}

#[tokio::test]
async fn history_lists_newest_first_and_undo_restores_by_suffix() {
    let Some(f) = fixture(FILE).await else { return };
    settings_ops::set(&f.ctx(), "schedule.morning", "07:00", "cli")
        .await
        .unwrap();
    f.clock.advance(jiff::SignedDuration::from_secs(60));
    settings_ops::set(&f.ctx(), "schedule.morning", "06:00", "cli")
        .await
        .unwrap();
    let changes = f.store.settings_history(10).await.unwrap();
    let newest = changes[0].id.simple().to_string();
    let text = settings_ops::history(&f.ctx(), 20).await.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with(&newest[newest.len() - 8..]), "{text}");
    assert!(
        lines[0].contains("2026-12-19 10:01:00Z") && lines[0].contains("cli  schedule  set"),
        "{text}"
    );
    assert!(lines[1].contains("2026-12-19 10:00:00Z"), "{text}");
    // Too short and unknown suffixes are refused.
    assert!(
        settings_ops::undo(
            &f.ctx(),
            &newest[newest.len() - 5..],
            "cli",
            settings_ops::Surface::Cli
        )
        .await
        .is_err()
    );
    assert!(
        settings_ops::undo(&f.ctx(), "000000", "cli", settings_ops::Surface::Cli)
            .await
            .is_err()
    );
    let text = settings_ops::undo(
        &f.ctx(),
        &newest[newest.len() - 6..],
        "cli",
        settings_ops::Surface::Cli,
    )
    .await
    .unwrap();
    assert!(text.starts_with("undid "), "{text}");
    assert_eq!(
        f.store.settings_all().await.unwrap(),
        vec![("schedule".to_string(), json!({"morning": "07:00"}))]
    );
    let shown = settings_ops::history(&f.ctx(), 1).await.unwrap();
    assert!(
        shown.contains(&format!("undo of {}", &newest[newest.len() - 8..])),
        "{shown}"
    );
    // The same change cannot be undone twice: the section moved on.
    let again = settings_ops::undo(
        &f.ctx(),
        &newest[newest.len() - 8..],
        "cli",
        settings_ops::Surface::Cli,
    )
    .await;
    assert!(again.unwrap_err().to_string().contains("changed since"));
}

#[tokio::test]
async fn apply_sets_the_restart_flag() {
    use letopis_core::ports::KvStore;
    let Some(f) = fixture(FILE).await else { return };
    let text = settings_ops::apply(&f.ctx()).await.unwrap();
    assert!(text.contains("restarts within"), "{text}");
    assert!(text.contains("at most 10 minutes"), "{text}");
    let flag = f
        .store
        .kv_get(settings_ops::RESTART_REQUESTED_KEY)
        .await
        .unwrap();
    assert_eq!(flag, Some(json!("2026-12-19T10:00:00Z")));
}

#[tokio::test]
async fn a_stale_undo_says_changed_since_even_when_the_restore_would_not_validate() {
    let Some(f) = fixture(FILE).await else { return };
    // Written past the checks: the stored state before change B is not valid.
    f.put("schedule", json!({"morning": "25:00"})).await;
    f.put("schedule", json!({"morning": "07:00"})).await;
    let b = f.store.settings_history(1).await.unwrap()[0].id;
    f.put("schedule", json!({"morning": "08:00"})).await;
    let err = settings_ops::undo(
        &f.ctx(),
        &b.simple().to_string()[26..],
        "cli",
        settings_ops::Surface::Cli,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("changed since"), "{err}");
}

#[tokio::test]
async fn undo_accepts_an_id_pasted_with_dashes() {
    let Some(f) = fixture(FILE).await else { return };
    settings_ops::set(&f.ctx(), "schedule.morning", "07:00", "cli")
        .await
        .unwrap();
    let id = f.store.settings_history(1).await.unwrap()[0].id.to_string();
    let pasted = &id[id.len() - 17..];
    assert!(pasted.contains('-'));
    let text = settings_ops::undo(&f.ctx(), pasted, "cli", settings_ops::Surface::Cli)
        .await
        .unwrap();
    assert!(text.starts_with("undid "), "{text}");
}

#[tokio::test]
async fn import_validates_the_whole_result_before_writing_and_skips_empty_sections() {
    let Some(f) = fixture(FILE).await else { return };
    // `[reasoning]` is empty: nothing to store.
    let text = settings_ops::import(&f.ctx(), false, "import")
        .await
        .unwrap();
    assert!(text.contains("skipped reasoning: nothing in it"), "{text}");
    assert!(
        !f.store
            .settings_all()
            .await
            .unwrap()
            .iter()
            .any(|(n, _)| n == "reasoning")
    );
    // A file whose own schedule is invalid: the import is refused and writes nothing.
    let bad = FILE.replace("08:30", "25:00");
    let g = fixture(&bad).await.unwrap();
    assert!(
        settings_ops::import(&g.ctx(), false, "import")
            .await
            .is_err()
    );
    assert_eq!(history_len(&g).await, 0);
}

#[tokio::test]
async fn unset_of_a_nested_key_prunes_empty_parents_in_one_change() {
    let Some(f) = fixture(FILE).await else { return };
    f.put(
        "providers",
        json!({"qwen": {"model": "m2"}, "other": {"kind": "openai", "base_url": "http://127.0.0.1:9/v1", "model": "x"}}),
    )
    .await;
    let before = history_len(&f).await;
    settings_ops::unset(&f.ctx(), "providers.qwen.model", "cli")
        .await
        .unwrap();
    assert_eq!(history_len(&f).await, before + 1);
    let stored = f.store.settings_all().await.unwrap();
    assert_eq!(
        stored,
        vec![(
            "providers".to_string(),
            json!({"other": {"kind": "openai", "base_url": "http://127.0.0.1:9/v1", "model": "x"}})
        )]
    );
}

#[tokio::test]
async fn a_plugin_config_path_is_set_and_reads_back_in_the_plugin_config() {
    let Some(f) = fixture(FILE).await else { return };
    let id = "11111111-2222-3333-4444-555555555555";
    let text = settings_ops::set(&f.ctx(), "plugins.finance.config.application_id", id, "cli")
        .await
        .unwrap();
    assert!(
        text.starts_with("set plugins.finance.config.application_id"),
        "{text}"
    );
    // Read it back the way the hub builds its config: the stored sections as the overlay.
    let stored = f.store.settings_all().await.unwrap();
    let mut overlay = toml::Table::new();
    for (name, value) in &stored {
        overlay.insert(name.clone(), json_to_toml(value));
    }
    let config = letopis_config::load_layered(
        &f.file,
        &overlay,
        &f.env,
        &letopis_config::SecretValues::new(),
        letopis_config::ResolveMode::Lenient,
    )
    .unwrap();
    let entry = config
        .plugins
        .entries
        .get("finance")
        .expect("the finance entry");
    assert_eq!(
        entry
            .config
            .get("application_id")
            .and_then(toml::Value::as_str),
        Some(id)
    );
}

fn json_to_toml(value: &serde_json::Value) -> toml::Value {
    match value {
        serde_json::Value::Null => toml::Value::String(String::new()),
        serde_json::Value::Bool(flag) => toml::Value::Boolean(*flag),
        serde_json::Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(int), _) => toml::Value::Integer(int),
            (None, Some(float)) => toml::Value::Float(float),
            _ => toml::Value::String(number.to_string()),
        },
        serde_json::Value::String(text) => toml::Value::String(text.clone()),
        serde_json::Value::Array(items) => {
            toml::Value::Array(items.iter().map(json_to_toml).collect())
        }
        serde_json::Value::Object(map) => {
            let mut table = toml::Table::new();
            for (key, item) in map {
                table.insert(key.clone(), json_to_toml(item));
            }
            toml::Value::Table(table)
        }
    }
}
