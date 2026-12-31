//! The manifest and `initialize`: config and key validation, over a real protocol pipe.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use jiff::Timestamp;
use letopis_finance::{Config, FinancePlugin, FixedClock};
use letopis_plugin_sdk::{Manifest, serve};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const APP_ID: &str = "0b9c3a0e-6a4f-4d0e-9d3e-1d2f6f7a8b9c";

fn good_config() -> Value {
    json!({
        "application_id": APP_ID,
        "redirect_url": "https://example.test/callback",
    })
}

/// Sends `initialize` to a fresh plugin and returns the whole response line.
async fn initialize(config: Value, secrets: Value) -> Value {
    common::ring_provider();
    let data_dir = tempfile::tempdir().expect("data dir");
    let (host_end, plugin_end) = tokio::io::duplex(64 * 1024);
    let (plugin_read, plugin_write) = tokio::io::split(plugin_end);
    let clock = Arc::new(FixedClock::new(Timestamp::UNIX_EPOCH));
    let task = tokio::spawn(serve(FinancePlugin::new(clock), plugin_read, plugin_write));
    let (host_read, mut host_write) = tokio::io::split(host_end);
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocol": 1, "plugin": "finance", "config": config, "secrets": secrets,
        "data_dir": data_dir.path(), "time_zone": "Europe/Sofia", "now": "2026-12-20T00:00:00Z",
    }});
    host_write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("write");
    let mut lines = BufReader::new(host_read).lines();
    let line = lines.next_line().await.expect("read").expect("a response");
    drop(host_write);
    task.abort();
    serde_json::from_str(&line).expect("json")
}

fn key_secret() -> Value {
    json!({"enable_banking_key": common::TEST_PRIVATE_KEY})
}

fn error_message(response: &Value) -> String {
    response["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("expected an error, got {response}"))
        .to_owned()
}

#[test]
fn the_manifest_parses_with_the_sdk_parser() {
    let m = Manifest::parse(include_str!("../plugin.toml")).expect("parses");
    assert_eq!(m.name, "finance");
    assert_eq!(m.protocol, 1);
    assert_eq!(m.command, ["letopis-finance"]);
    assert!(m.sensitive);
    assert_eq!(m.secrets, ["enable_banking_key"]);
    assert_eq!(m.network, ["api.enablebanking.com"]);
    let jobs: Vec<(&str, u32)> = m
        .jobs
        .iter()
        .map(|j| (j.name.as_str(), j.every_minutes))
        .collect();
    assert_eq!(jobs, vec![("sync", 360)]);
    let commands: Vec<&str> = m.commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        commands,
        [
            "check",
            "banks",
            "connect",
            "complete",
            "sync",
            "accounts",
            "label",
            "include",
            "disconnect",
            "delete"
        ]
    );
}

#[tokio::test]
async fn initialize_with_good_config_and_key_answers_name_and_version() {
    let r = initialize(good_config(), key_secret()).await;
    assert_eq!(r["result"]["name"], "finance");
    assert_eq!(r["result"]["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn a_missing_application_id_names_the_key() {
    let mut config = good_config();
    config
        .as_object_mut()
        .expect("object")
        .remove("application_id");
    let message = error_message(&initialize(config, key_secret()).await);
    assert!(message.contains("application_id"), "{message}");
}

#[tokio::test]
async fn a_non_https_redirect_url_names_the_key() {
    let mut config = good_config();
    config["redirect_url"] = json!("http://example.test/callback");
    let message = error_message(&initialize(config, key_secret()).await);
    assert!(message.contains("redirect_url"), "{message}");
}

#[tokio::test]
async fn an_unparsable_key_names_the_secret_and_never_echoes_it() {
    let secret = "-----BEGIN PRIVATE KEY-----\nTOPSECRETTEXT\n-----END PRIVATE KEY-----\n";
    let r = initialize(good_config(), json!({"enable_banking_key": secret})).await;
    let message = error_message(&r);
    assert!(message.contains("enable_banking_key"), "{message}");
    assert!(!r.to_string().contains("TOPSECRETTEXT"), "{r}");
}

#[tokio::test]
async fn a_missing_key_names_the_secret() {
    let message = error_message(&initialize(good_config(), json!({})).await);
    assert!(message.contains("enable_banking_key"), "{message}");
}

#[test]
fn the_money_in_config_defaults_and_parses() {
    let map = json!({
        "application_id": APP_ID,
        "redirect_url": "https://example.test/callback",
    });
    let config = Config::from_map(map.as_object().expect("object")).expect("config");
    assert!(config.money_in_captures, "the step is on by default");
    assert_eq!(config.money_in_min.to_string(), "20", "the default minimum");
    let map = json!({
        "application_id": APP_ID,
        "redirect_url": "https://example.test/callback",
        "money_in_captures": false,
        "money_in_min": "5.50",
    });
    let config = Config::from_map(map.as_object().expect("object")).expect("config");
    assert!(!config.money_in_captures);
    assert_eq!(config.money_in_min.to_string(), "5.50");
}

#[tokio::test]
async fn an_unparsable_money_in_min_names_the_key() {
    let mut config = good_config();
    config["money_in_min"] = json!("abc");
    let message = error_message(&initialize(config, key_secret()).await);
    assert!(message.contains("money_in_min"), "{message}");
}
