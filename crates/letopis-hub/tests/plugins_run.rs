//! Running plugins: the real `letopis-plugin-echo` as a child process under
//! supervision.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

mod plugin_support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use letopis_config::SecretValues;
use letopis_hub::plugins::{PluginState, SpawnSpec, find_plugin, spawn_and_init};
use letopis_plugin_sdk::Connection;
use plugin_support::{Quiet, echo_secrets, rig, start, wait_for};
use serde_json::{Map, Value};

const T: Duration = Duration::from_secs(10);

async fn tool(conn: &Connection, name: &str) -> Result<String, letopis_plugin_sdk::HostError> {
    conn.call_tool(name, Map::new(), T).await
}

async fn running(rig: &plugin_support::Rig) -> Connection {
    let registry = rig.registry.clone();
    wait_for("echo running", || {
        let registry = registry.clone();
        async move { registry.state("echo") == Some(PluginState::Running) }
    })
    .await;
    rig.registry.connection("echo").unwrap()
}

/// The plugin gets its config, the declared secret, a private data dir and the zone; and its
/// environment holds only PATH, HOME and TZ although the hub's holds more.
#[tokio::test]
async fn the_plugin_starts_with_its_secret_config_and_a_cleared_environment() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let conn = running(&rig).await;
    let init: Value = serde_json::from_str(&tool(&conn, "init").await.unwrap()).unwrap();
    assert_eq!(init["secrets"]["echo_token"], "tok-123");
    // A stored secret the manifest does not declare never reaches the plugin.
    assert_eq!(init["secrets"].as_object().unwrap().len(), 1);
    assert!(!init.to_string().contains("other-secret-value"));
    assert_eq!(init["config"]["a"], 1);
    assert_eq!(init["time_zone"], "Europe/Sofia");
    let data_dir = rig.data.path().join("plugins/echo");
    assert_eq!(init["data_dir"], data_dir.to_str().unwrap());
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&data_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    // The test process has CARGO_* and more; the plugin sees only three names.
    assert!(std::env::vars().count() > 3);
    assert_eq!(tool(&conn, "env").await.unwrap(), "HOME,PATH,TZ");
    supervisors.stop(Duration::from_secs(6)).await;
}

/// A killed child is started again after the delay, and `/status` words say so on the way.
#[tokio::test]
async fn a_crashed_plugin_is_restarted() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let first = running(&rig).await;
    let pid = tool(&first, "pid").await.unwrap();
    let _ = tool(&first, "crash").await; // exits 3: the call fails
    let registry = rig.registry.clone();
    wait_for("a restarted plugin", || {
        let registry = registry.clone();
        let pid = pid.clone();
        async move {
            let Some(conn) = registry.connection("echo") else {
                return false;
            };
            matches!(tool(&conn, "pid").await, Ok(now) if now != pid)
        }
    })
    .await;
    assert_eq!(rig.registry.state("echo"), Some(PluginState::Running));
    supervisors.stop(Duration::from_secs(6)).await;
}

/// The hub stopping sends `shutdown`; the process is gone afterwards.
#[tokio::test]
async fn stopping_the_supervisors_shuts_the_plugin_down() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let conn = running(&rig).await;
    let pid = tool(&conn, "pid").await.unwrap();
    let started = std::time::Instant::now();
    supervisors.stop(Duration::from_secs(6)).await;
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "the plugin left on shutdown"
    );
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    assert!(rig.registry.connection("echo").is_none());
    assert!(tool(&conn, "pid").await.is_err());
}

/// A declared secret that is not stored: the plugin is not started and `/status` names it.
#[tokio::test]
async fn a_missing_declared_secret_is_named_and_the_plugin_is_not_started() {
    let rig = rig(Arc::new(SecretValues::new()), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let registry = rig.registry.clone();
    wait_for("the missing secret", || {
        let registry = registry.clone();
        async move { registry.state("echo") == Some(PluginState::MissingSecret("echo_token".into())) }
    })
    .await;
    assert_eq!(
        rig.registry.status_lines(),
        ["plugin echo: missing secret echo_token"]
    );
    assert!(rig.registry.connection("echo").is_none());
    supervisors.stop(Duration::from_secs(6)).await;
}

/// The digest is checked again before every restart: a program swapped after the first start
/// is not run again; the plugin goes to `not approved` and is not restarted.
#[tokio::test]
async fn a_swapped_program_is_not_restarted() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let conn = running(&rig).await;
    let program = rig.root.path().join("echo/letopis-plugin-echo");
    // Replace the file (a new inode, as an installer would); the running process keeps its own.
    let mut bytes = std::fs::read(&program).unwrap();
    bytes.extend_from_slice(b"\0swapped");
    std::fs::remove_file(&program).unwrap();
    std::fs::write(&program, bytes).unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let _ = tool(&conn, "crash").await;
    let registry = rig.registry.clone();
    wait_for("not approved", || {
        let registry = registry.clone();
        async move { registry.state("echo") == Some(PluginState::NotApproved) }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.registry.state("echo"), Some(PluginState::NotApproved));
    supervisors.stop(Duration::from_secs(6)).await;
}

/// A plugin that stops answering and never exits is killed by the stop sequence.
#[tokio::test]
async fn a_stuck_plugin_is_killed_on_stop() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("stuck");
    std::fs::create_dir_all(&dir).unwrap();
    let script = "#!/bin/sh\nread line\nid=${line#*\\\"id\\\":}\nid=${id%%,*}\n\
        echo \"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"result\\\":{\\\"name\\\":\\\"stuck\\\",\\\"version\\\":\\\"1\\\"}}\"\n\
        exec sleep 300\n";
    std::fs::write(dir.join("run"), script).unwrap();
    std::fs::set_permissions(
        dir.join("run"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "name = \"stuck\"\nversion = \"1\"\ndescription = \"x\"\nprotocol = 1\ncommand = [\"run\"]\n",
    )
    .unwrap();
    let found = find_plugin(root.path(), "stuck").unwrap();
    let data = tempfile::tempdir().unwrap();
    let process = spawn_and_init(
        SpawnSpec {
            found,
            config: Map::new(),
            secrets: BTreeMap::new(),
            data_dir: data.path().join("p"),
            time_zone: "UTC".into(),
            now: "2026-12-19T10:00:00Z".parse().unwrap(),
        },
        Arc::new(Quiet),
    )
    .await
    .unwrap();
    let pid = process.id().unwrap();
    assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());
    process
        .stop_within(Duration::from_millis(150), Duration::from_millis(150))
        .await;
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

/// A plugin that closes its stdout but keeps running is killed and started again.
#[tokio::test]
async fn a_plugin_that_closes_stdout_is_killed_and_restarted() {
    let rig = rig(echo_secrets(), Arc::new(Quiet)).await;
    let supervisors = start(&rig);
    let first = running(&rig).await;
    let pid = tool(&first, "pid").await.unwrap();
    let _ = tool(&first, "close_stdout").await; // becomes a silent sleeper: the call fails
    let registry = rig.registry.clone();
    wait_for("a new process", || {
        let registry = registry.clone();
        let pid = pid.clone();
        async move {
            let Some(conn) = registry.connection("echo") else {
                return false;
            };
            matches!(tool(&conn, "pid").await, Ok(now) if now != pid)
        }
    })
    .await;
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the old process was killed"
    );
    supervisors.stop(Duration::from_secs(6)).await;
}
