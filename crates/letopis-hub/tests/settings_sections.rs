//! The settings sections view: the file and database sections as data, the
//! owner's view — over the memory store, so no database is needed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::tz::TimeZone;
use letopis_core::admin::{BootstrapKind, KeyLayer, SectionSource, ValueKind, ValueType};
use letopis_core::ports::{Clock, SettingsRepo};
use letopis_hub::SimClock;
use letopis_hub::settings_ops::{self, SettingsCtx};
use letopis_testkit::MemoryStore;
use serde_json::json;

const FILE: &str = r#"
[general]
time_zone = "UTC"

[discord]
token = "secret:discord_token"

[api]
listen = "127.0.0.1:8790"
recall_floor = 0.6

[database]
url = "postgres://x/y"
"#;

struct Fixture {
    store: Arc<MemoryStore>,
    env: BTreeMap<String, String>,
    clock: SimClock,
    file: String,
}

impl Fixture {
    fn new(file: &str, env: BTreeMap<String, String>) -> Self {
        Self {
            store: Arc::new(MemoryStore::new()),
            env,
            clock: SimClock::at(TimeZone::UTC, "2026-12-19T10:00:00Z".parse().unwrap()),
            file: file.to_string(),
        }
    }

    fn ctx(&self) -> SettingsCtx<'_> {
        SettingsCtx {
            store: &*self.store,
            file_text: &self.file,
            env: &self.env,
            key: None,
            clock: &self.clock,
        }
    }

    async fn put(&self, section: &str, value: serde_json::Value) {
        self.store
            .set_section(section, Some(value), "test", self.clock.now())
            .await
            .unwrap();
    }
}

/// The section by name.
fn section<'a>(
    sections: &'a [letopis_core::admin::SectionView],
    name: &str,
) -> &'a letopis_core::admin::SectionView {
    sections
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no section {name}"))
}

/// The key at `path`.
fn key<'a>(
    sections: &'a [letopis_core::admin::SectionView],
    path: &str,
) -> &'a letopis_core::admin::KeyView {
    sections
        .iter()
        .flat_map(|s| s.keys.iter())
        .find(|k| k.path == path)
        .unwrap_or_else(|| panic!("no key {path}"))
}

/// Every section from the file and the database, sorted by name.
#[tokio::test]
async fn lists_every_section_from_file_and_database_sorted() {
    let f = Fixture::new(FILE, BTreeMap::new());
    f.put("schedule", json!({"morning": "08:30"})).await;
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["api", "database", "discord", "general", "schedule"]);
}

/// The source says where the section comes from.
#[tokio::test]
async fn source_says_file_db_or_both() {
    let f = Fixture::new(FILE, BTreeMap::new());
    f.put("general", json!({"time_zone": "Europe/Sofia"})).await;
    f.put("schedule", json!({"morning": "08:30"})).await;
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(
        section(&sections, "general").source,
        SectionSource::DbAndFile
    );
    assert_eq!(section(&sections, "schedule").source, SectionSource::Db);
    assert_eq!(section(&sections, "discord").source, SectionSource::File);
}

/// A whole bootstrap section has no keys.
#[tokio::test]
async fn a_whole_bootstrap_section_has_no_keys() {
    let f = Fixture::new(FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let database = section(&sections, "database");
    assert_eq!(database.bootstrap, BootstrapKind::Whole);
    assert!(database.keys.is_empty());
}

/// A partly bootstrap section shows only its other keys.
#[tokio::test]
async fn a_partly_bootstrap_section_shows_only_its_other_keys() {
    let f = Fixture::new(FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let api = section(&sections, "api");
    assert_eq!(api.bootstrap, BootstrapKind::Partly);
    let paths: Vec<&str> = api.keys.iter().map(|k| k.path.as_str()).collect();
    assert_eq!(paths, ["api.recall_floor"]);
}

/// A secret reference is a reference; a literal is hidden and its text appears nowhere
/// in the serialised result.
#[tokio::test]
async fn a_secret_reference_is_a_reference_and_a_literal_is_hidden() {
    let f = Fixture::new(FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let token = key(&sections, "discord.token");
    assert_eq!(token.kind, ValueKind::Reference);
    assert_eq!(token.value, "secret:discord_token");
    let literal = format!("{FILE}\n[telegram]\ntoken = \"LITERAL-SECRET-XYZ\"\n");
    let f = Fixture::new(&literal, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let token = key(&sections, "telegram.token");
    assert_eq!(token.kind, ValueKind::Hidden);
    assert_eq!(token.value, "<literal hidden>");
    let json = serde_json::to_string(&sections).unwrap();
    assert!(!json.contains("LITERAL-SECRET-XYZ"), "{json}");
}

/// Arrays and nested tables become leaves.
#[tokio::test]
async fn arrays_and_nested_tables_become_leaves() {
    let file = format!("{FILE}\n[schedule]\ntags = [\"a\", \"b\"]\n\n[schedule.sub]\nkey = 1\n");
    let f = Fixture::new(&file, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(key(&sections, "schedule.tags").value, "[\"a\", \"b\"]");
    assert_eq!(key(&sections, "schedule.sub.key").value, "1");
    assert_eq!(key(&sections, "schedule.sub.key").kind, ValueKind::Plain);
}

/// A non-string value in a secret field is hidden.
#[tokio::test]
async fn a_non_string_value_in_a_secret_field_is_hidden() {
    let file = format!("{FILE}\n[speech]\napi_key = 123\n");
    let f = Fixture::new(&file, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let api_key = key(&sections, "speech.api_key");
    assert_eq!(api_key.kind, ValueKind::Hidden);
    assert_eq!(api_key.value, "<literal hidden>");
}

/// A secret field under a wildcard provider is hidden; the provider's other keys are not.
#[tokio::test]
async fn a_secret_field_under_a_wildcard_provider_is_hidden() {
    let file = format!("{FILE}\n[providers.main]\napi_key = \"sk-literal\"\nmodel = \"m\"\n");
    let f = Fixture::new(&file, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(
        key(&sections, "providers.main.api_key").kind,
        ValueKind::Hidden
    );
    assert_eq!(
        key(&sections, "providers.main.model").kind,
        ValueKind::Plain
    );
    let json = serde_json::to_string(&sections).unwrap();
    assert!(!json.contains("sk-literal"), "{json}");
}

/// An environment override wins and is marked `Env`.
#[tokio::test]
async fn env_layer_wins_and_is_marked() {
    let mut env = BTreeMap::new();
    env.insert(
        "LETOPIS_GENERAL_TIME_ZONE".to_string(),
        "Europe/Sofia".to_string(),
    );
    let f = Fixture::new(FILE, env);
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    let zone = key(&sections, "general.time_zone");
    assert_eq!(zone.value, "Europe/Sofia");
    assert_eq!(zone.layer, KeyLayer::Env);
}

/// A stored value is marked `Db`.
#[tokio::test]
async fn a_stored_value_is_marked_db() {
    let f = Fixture::new(FILE, BTreeMap::new());
    f.put("schedule", json!({"morning": "08:30"})).await;
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(key(&sections, "schedule.morning").layer, KeyLayer::Db);
}

/// A file value is marked `File`.
#[tokio::test]
async fn a_file_value_is_marked_file() {
    let f = Fixture::new(FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(key(&sections, "general.time_zone").layer, KeyLayer::File);
    assert_eq!(key(&sections, "api.recall_floor").layer, KeyLayer::File);
}

/// The `[types]` section of tests 12-14: one key of every TOML shape, plus an array of
/// tables.
const TYPES_FILE: &str = r#"
[types]
flag = true
num = 3
ratio = 0.6
name = "x"
tags = ["a", "b"]
nums = [1, 2]
at = 2026-12-19T10:00:00Z

[[types.entries]]
key = 1
"#;

/// The type follows the value: a bool, an integer, a float, a string, a list of
/// strings, a list of numbers, an array of tables, a TOML datetime.
#[tokio::test]
async fn types_follow_the_value() {
    let f = Fixture::new(TYPES_FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(key(&sections, "types.flag").ty, ValueType::Bool);
    assert_eq!(key(&sections, "types.num").ty, ValueType::Number);
    assert_eq!(key(&sections, "types.ratio").ty, ValueType::Number);
    assert_eq!(key(&sections, "types.name").ty, ValueType::Text);
    assert_eq!(key(&sections, "types.tags").ty, ValueType::List);
    assert_eq!(key(&sections, "types.nums").ty, ValueType::List);
    assert_eq!(key(&sections, "types.entries").ty, ValueType::Complex);
    assert_eq!(key(&sections, "types.at").ty, ValueType::Complex);
}

/// A list gives its scalar items as text: strings without quotes, the rest as TOML
/// writes them.
#[tokio::test]
async fn a_list_gives_its_scalar_items_as_text() {
    let f = Fixture::new(TYPES_FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    assert_eq!(key(&sections, "types.tags").items, ["a", "b"]);
    assert_eq!(key(&sections, "types.nums").items, ["1", "2"]);
}

/// Items are empty for every other type: a scalar, a datetime, an array of tables.
#[tokio::test]
async fn items_are_empty_for_every_other_type() {
    let f = Fixture::new(TYPES_FILE, BTreeMap::new());
    let sections = settings_ops::sections(&f.ctx()).await.unwrap();
    for path in [
        "types.flag",
        "types.num",
        "types.ratio",
        "types.name",
        "types.at",
        "types.entries",
    ] {
        assert!(key(&sections, path).items.is_empty(), "{path}");
    }
}
