//! Integration tests for the config layers: file, database overlay, environment, `secret:`
//! references, bootstrap keys.

// The helpers below are test code too; the lint exemptions only cover `#[test]` bodies.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;

use jiff::civil::Time;
use letopis_config::{ConfigError, ResolveMode, SecretValues, load_layered, load_str};
use pretty_assertions::assert_eq;
use secrecy::SecretString;

/// A valid file with three providers (`a`, `b`, `c`) and both schedule keys.
pub const FILE: &str = r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "postgres://letopis@db/letopis"

[discord]
token = "tok"
owner_id = 42

[providers.a]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
vision = true

[providers.b]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"

[providers.c]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["a"]
check = ["a"]
chat = ["a", "c"]
vision = ["a"]
tidy = ["a"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#;

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap()
}

fn layered(
    overlay: &str,
    env: &BTreeMap<String, String>,
) -> Result<letopis_config::Config, ConfigError> {
    load_layered(
        FILE,
        &table(overlay),
        env,
        &SecretValues::new(),
        ResolveMode::Strict,
    )
}

fn at(hour: i8, minute: i8) -> Time {
    Time::new(hour, minute, 0, 0).unwrap()
}

#[test]
fn overlay_replaces_one_key_and_keeps_its_sibling() {
    let config = layered("[schedule]\nmorning = \"07:00\"\n", &common::env()).unwrap();
    assert_eq!(config.schedule.morning, at(7, 0));
    assert_eq!(config.schedule.evening_review, at(19, 0));
}

#[test]
fn overlay_array_replaces_the_files_array() {
    let config = layered("[roles]\nchat = [\"b\"]\n", &common::env()).unwrap();
    assert_eq!(config.roles.chat, vec!["b".to_string()]);
}

#[test]
fn env_beats_the_overlay() {
    let env = BTreeMap::from([("LETOPIS_SCHEDULE_MORNING".to_string(), "06:15".to_string())]);
    let config = layered("[schedule]\nmorning = \"07:00\"\n", &env).unwrap();
    assert_eq!(config.schedule.morning, at(6, 15));
}

#[test]
fn invalid_overlay_value_names_its_path() {
    let err = layered("[schedule]\nmorning = \"25:00\"\n", &common::env()).unwrap_err();
    match err {
        ConfigError::Invalid { path, .. } => assert_eq!(path, "schedule.morning"),
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn empty_overlay_equals_load_str() {
    let layered_config = layered("", &common::env()).unwrap();
    assert_eq!(layered_config, load_str(FILE, &common::env()).unwrap());
}

fn with_discord_token(reference: &str) -> String {
    FILE.replace("token = \"tok\"", &format!("token = \"{reference}\""))
}

fn secrets(pairs: &[(&str, &str)]) -> SecretValues {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), SecretString::new((*v).to_string().into())))
        .collect()
}

fn invalid_path(err: ConfigError) -> (String, String) {
    match err {
        ConfigError::Invalid { path, message } => (path, message),
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn secret_ref_resolves_from_the_map() {
    let file = with_discord_token("secret:discord_token");
    let map = secrets(&[("discord_token", "sekrit-value")]);
    let config = load_layered(
        &file,
        &toml::Table::new(),
        &common::env(),
        &map,
        ResolveMode::Strict,
    )
    .unwrap();
    assert_eq!(config.discord.token.expose(), "sekrit-value");
    assert!(!format!("{config:?}").contains("sekrit-value"));
}

#[test]
fn missing_secret_names_path_and_name() {
    let file = with_discord_token("secret:discord_token");
    let err = load_layered(
        &file,
        &toml::Table::new(),
        &common::env(),
        &SecretValues::new(),
        ResolveMode::Strict,
    )
    .unwrap_err();
    let (path, message) = invalid_path(err);
    assert_eq!(path, "discord.token");
    assert!(
        message.contains("secret discord_token is not set"),
        "{message}"
    );
}

#[test]
fn bad_secret_name_is_an_error() {
    let file = with_discord_token("secret:Bad-Name");
    let err = load_str(&file, &common::env()).unwrap_err();
    assert_eq!(invalid_path(err).0, "discord.token");
}

#[test]
fn load_str_with_a_secret_ref_says_not_set() {
    let file = with_discord_token("secret:discord_token");
    let (path, message) = invalid_path(load_str(&file, &common::env()).unwrap_err());
    assert_eq!(path, "discord.token");
    assert!(
        message.contains("secret discord_token is not set"),
        "{message}"
    );
}

#[test]
fn lenient_mode_placeholders_unresolvable_refs() {
    let file = with_discord_token("secret:discord_token").replace(
        "url = \"postgres://letopis@db/letopis\"",
        "url = \"env:NOPE\"",
    );
    let config = load_layered(
        &file,
        &toml::Table::new(),
        &common::env(),
        &SecretValues::new(),
        ResolveMode::Lenient,
    )
    .unwrap();
    assert!(!config.discord.token.expose().is_empty());
    // Strict mode still refuses the same input.
    assert!(
        load_layered(
            &file,
            &toml::Table::new(),
            &common::env(),
            &SecretValues::new(),
            ResolveMode::Strict
        )
        .is_err()
    );
}

use letopis_config::{check_overlay, split_bootstrap};

fn refused_path(overlay: &str) -> String {
    match check_overlay(&table(overlay)).unwrap_err() {
        ConfigError::Invalid { path, .. } | ConfigError::LiteralSecret { path } => path,
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn bootstrap_keys_are_refused_one_by_one() {
    assert_eq!(refused_path("[database]\nurl = \"env:X\"\n"), "database");
    assert_eq!(
        refused_path("[secrets]\nmaster_key = \"env:X\"\n"),
        "secrets"
    );
    assert_eq!(
        refused_path("[general]\ndata_dir = \"/x\"\n"),
        "general.data_dir"
    );
    assert_eq!(refused_path("[vault]\ndir = \"/x\"\n"), "vault.dir");
    assert_eq!(
        refused_path("[api]\nlisten = \"0.0.0.0:1\"\n"),
        "api.listen"
    );
    assert_eq!(
        refused_path("[web]\nlisten = \"127.0.0.1:8791\"\n"),
        "web.listen"
    );
}

#[test]
fn ordinary_overlay_keys_pass() {
    check_overlay(&table("[api]\nrecall_floor = 0.5\n")).unwrap();
    check_overlay(&table("[general]\ntime_zone = \"UTC\"\n")).unwrap();
}

#[test]
fn literal_secret_is_refused_and_reference_passes() {
    let err = check_overlay(&table("[providers.x]\napi_key = \"sk-abc\"\n")).unwrap_err();
    assert!(matches!(&err, ConfigError::LiteralSecret { path } if path == "providers.x.api_key"));
    check_overlay(&table("[providers.x]\napi_key = \"secret:x_key\"\n")).unwrap();
    // An empty reference body and an empty string are literals; a number is a shape error.
    assert_eq!(
        refused_path("[discord]\ntoken = \"env:\"\n"),
        "discord.token"
    );
    assert_eq!(refused_path("[discord]\ntoken = \"\"\n"), "discord.token");
    assert_eq!(refused_path("[discord]\ntoken = 5\n"), "discord.token");
    assert_eq!(refused_path("[providers]\nx = 5\n"), "providers.x");
}

#[test]
fn a_bad_overlay_still_loads_through_load_layered_when_it_validates() {
    let overlay = table("[discord]\ntoken = \"tok2\"\n");
    assert!(check_overlay(&overlay).is_err());
    let config = load_layered(
        FILE,
        &overlay,
        &common::env(),
        &SecretValues::new(),
        ResolveMode::Strict,
    )
    .unwrap();
    assert_eq!(config.discord.token.expose(), "tok2");
}

#[test]
fn split_bootstrap_separates_the_example_file() {
    let example = table(include_str!("../../../letopis.example.toml"));
    let (bootstrap, rest) = split_bootstrap(&example);
    assert!(bootstrap.contains_key("database"));
    assert!(
        bootstrap["general"]
            .as_table()
            .unwrap()
            .contains_key("data_dir")
    );
    assert!(bootstrap["vault"].as_table().unwrap().contains_key("dir"));
    assert!(!rest.contains_key("database"));
    let general = rest["general"].as_table().unwrap();
    assert!(general.contains_key("time_zone"));
    assert!(!general.contains_key("data_dir"));
    assert!(!rest.contains_key("vault"));

    let (_, rest) = split_bootstrap(&table("[api]\nlisten = \"0.0.0.0:1\"\n"));
    assert!(!rest.contains_key("api"));
}

#[test]
fn lenient_mode_still_errors_on_a_bad_secret_name() {
    let file = with_discord_token("secret:Bad-Name");
    let err = load_layered(
        &file,
        &toml::Table::new(),
        &common::env(),
        &SecretValues::new(),
        ResolveMode::Lenient,
    )
    .unwrap_err();
    assert_eq!(invalid_path(err).0, "discord.token");
}

use letopis_config::{Bootstrap, load_bootstrap_str};

#[test]
fn bootstrap_reads_env_and_file_refs() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("master");
    std::fs::write(&key_path, "master-key-text\n").unwrap();
    let text = format!(
        "[database]\nurl = \"env:DB\"\n\n[secrets]\nmaster_key = \"file:{}\"\n",
        key_path.display()
    );
    let env = BTreeMap::from([("DB".to_string(), "postgres://x/y".to_string())]);
    let bootstrap = load_bootstrap_str(&text, &env).unwrap();
    assert_eq!(bootstrap.database_url.expose(), "postgres://x/y");
    assert_eq!(bootstrap.master_key.unwrap().expose(), "master-key-text");
}

#[test]
fn bootstrap_loads_even_when_the_rest_is_broken() {
    let broken = FILE.replace("quick_pass = [\"a\"]", "quick_pass = [\"nope\"]");
    assert!(load_str(&broken, &common::env()).is_err());
    let Bootstrap {
        database_url,
        master_key,
    } = load_bootstrap_str(&broken, &common::env()).unwrap();
    assert_eq!(database_url.expose(), "postgres://letopis@db/letopis");
    assert!(master_key.is_none());
}

#[test]
fn bootstrap_refuses_secret_refs_and_unknown_keys() {
    let secret_url = "[database]\nurl = \"secret:db\"\n";
    let err = load_bootstrap_str(secret_url, &common::env()).unwrap_err();
    assert!(
        err.to_string()
            .contains("secret: refs are not allowed in bootstrap keys")
    );
    let unknown = "[database]\nurl = \"x\"\nextra = 1\n";
    assert!(load_bootstrap_str(unknown, &common::env()).is_err());
    let unknown = "[database]\nurl = \"x\"\n[secrets]\nother = 1\n";
    assert!(load_bootstrap_str(unknown, &common::env()).is_err());
}

#[test]
fn load_layered_refuses_secret_refs_in_bootstrap_keys() {
    let file = FILE.replace("postgres://letopis@db/letopis", "secret:db");
    let map = secrets(&[("db", "postgres://x/y")]);
    let err = load_layered(
        &file,
        &toml::Table::new(),
        &common::env(),
        &map,
        ResolveMode::Strict,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("not allowed in bootstrap keys"),
        "{err}"
    );
}

#[test]
fn load_str_accepts_a_secrets_section_and_env_overrides_the_master_key() {
    let file = format!("{FILE}\n[secrets]\nmaster_key = \"file:/nonexistent\"\n");
    load_str(&file, &common::env()).unwrap();
    let env = BTreeMap::from([(
        "LETOPIS_SECRETS_MASTER_KEY".to_string(),
        "from-env".to_string(),
    )]);
    let bootstrap = load_bootstrap_str(&file, &env).unwrap();
    assert_eq!(bootstrap.master_key.unwrap().expose(), "from-env");
}
