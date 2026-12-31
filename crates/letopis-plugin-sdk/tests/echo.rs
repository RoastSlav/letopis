//! The echo plugin as a real child process, over stdio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use common::{Recorder, init_params};
use jiff::Timestamp;
use letopis_plugin_sdk::Connection;
use serde_json::json;

const T: Duration = Duration::from_secs(10);

#[allow(clippy::disallowed_methods, reason = "test spawns the echo plugin")]
fn spawn_echo() -> tokio::process::Child {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_letopis-plugin-echo"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn the_echo_plugin_answers_over_stdio_and_exits_on_shutdown() {
    let mut child = spawn_echo();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let rec = Arc::new(Recorder::default());
    let conn = Connection::new(stdout, stdin, rec.clone());

    let info = conn.initialize(init_params(), T).await.unwrap();
    assert_eq!(info.name, "test");

    let args = json!({"text": "hi"}).as_object().unwrap().clone();
    assert_eq!(
        conn.call_tool("say", args, T).await.unwrap(),
        "{\"text\":\"hi\"}"
    );

    let now: Timestamp = "2026-12-19T11:00:00Z".parse().unwrap();
    assert_eq!(
        conn.run_job("capture", now, T).await.unwrap(),
        "ran capture"
    );
    assert_eq!(rec.captures.lock().unwrap().len(), 1);

    assert_eq!(
        conn.run_command("hello", vec!["x".into()], T)
            .await
            .unwrap(),
        "hello x"
    );

    conn.shutdown(T).await.unwrap();
    let status = tokio::time::timeout(T, child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status:?}");
}

#[tokio::test]
async fn the_slow_tool_sleeps_then_answers() {
    let mut child = spawn_echo();
    let conn = Connection::new(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        Arc::new(Recorder::default()),
    );
    conn.initialize(init_params(), T).await.unwrap();
    let args = json!({"ms": 150}).as_object().unwrap().clone();
    let started = std::time::Instant::now();
    assert_eq!(
        conn.call_tool("slow", args.clone(), T).await.unwrap(),
        "slept 150"
    );
    assert!(started.elapsed() >= Duration::from_millis(150));
    let err = conn
        .call_tool("slow", args, Duration::from_millis(20))
        .await
        .unwrap_err();
    assert_eq!(err, letopis_plugin_sdk::HostError::Timeout);
}
