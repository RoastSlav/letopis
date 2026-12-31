//! The plugins' tools for Bayun: the real echo plugin behind
//! `HubPluginTools`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

mod plugin_support;

use std::sync::Arc;
use std::time::Duration;

use letopis_core::ports::{PluginCallError, PluginTools};
use letopis_hub::plugins::{HubPluginTools, PluginState};
use plugin_support::{Quiet, echo_secrets, rig, start, wait_for};
use serde_json::json;

async fn running(rig: &plugin_support::Rig) {
    let registry = rig.registry.clone();
    wait_for("echo running", || {
        let registry = registry.clone();
        async move { registry.state("echo") == Some(PluginState::Running) }
    })
    .await;
}

fn tools(rig: &plugin_support::Rig, timeout_ms: u64, max_bytes: usize) -> HubPluginTools {
    HubPluginTools::new(
        rig.registry.clone(),
        Duration::from_millis(timeout_ms),
        max_bytes,
    )
}

#[tokio::test]
async fn list_gives_the_declared_tools_with_params_even_before_the_plugin_runs() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let listed = tools(&rig, 300, 1000).list();
    let names: Vec<_> = listed.iter().map(|t| t.tool.as_str()).collect();
    assert_eq!(names, ["say", "slow"]);
    assert_eq!(listed[0].plugin, "echo");
    assert_eq!(listed[0].params["text"], "What to echo");
    assert_eq!(listed[0].description, "Echoes its arguments.");
    assert!(!listed[0].sensitive);
}

#[tokio::test]
async fn call_echoes_the_args() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    running(&rig).await;
    let text = tools(&rig, 5000, 1000)
        .call("echo", "say", json!({"text": "hi"}))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        json!({"text": "hi"})
    );
    supervisors.stop(Duration::from_secs(6)).await;
}

#[tokio::test]
async fn an_unknown_plugin_is_unknown_and_running_follows_the_state() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let port = tools(&rig, 300, 1000);
    let err = port.call("nope", "say", json!({})).await.unwrap_err();
    assert_eq!(err, PluginCallError::UnknownPlugin("nope".into()));
    assert!(!port.running("echo"));
    let supervisors = start(&rig);
    running(&rig).await;
    assert!(port.running("echo"));
    supervisors.stop(Duration::from_secs(6)).await;
}

#[tokio::test]
async fn a_plugin_that_is_not_running_is_not_running() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let err = tools(&rig, 300, 1000)
        .call("echo", "say", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err, PluginCallError::NotRunning("echo".into()));
}

#[tokio::test]
async fn an_unknown_tool_is_unknown() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    running(&rig).await;
    let err = tools(&rig, 5000, 1000)
        .call("echo", "nope", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, PluginCallError::UnknownTool(_)), "{err:?}");
    supervisors.stop(Duration::from_secs(6)).await;
}

#[tokio::test]
async fn a_tool_that_sleeps_past_the_timeout_times_out() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    running(&rig).await;
    let err = tools(&rig, 300, 1000)
        .call("echo", "slow", json!({"ms": 3000}))
        .await
        .unwrap_err();
    assert_eq!(err, PluginCallError::Timeout);
    supervisors.stop(Duration::from_secs(6)).await;
}

#[tokio::test]
async fn output_over_the_cap_is_cut_on_a_character_boundary() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    running(&rig).await;
    // The echoed JSON is far over 21 bytes; 21 falls inside a two-byte character.
    let text = tools(&rig, 5000, 21)
        .call("echo", "say", json!({"text": "ééééééééééééééééééééé"}))
        .await
        .unwrap();
    assert!(text.ends_with("[cut]"), "{text}");
    assert!(text.len() <= 21 + "\n[cut]".len());
    supervisors.stop(Duration::from_secs(6)).await;
}
