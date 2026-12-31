//! `letopis plugin run`: the notice sink, the echo `hello` command and the one-shot
//! run, with the real echo plugin over the in-memory store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

mod plugin_support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_hub::plugins::run::{RunEnv, run_command};
use letopis_hub::plugins::{NoticeSink, Notices, PluginCalls};
use letopis_memory::MemoryStore;
use letopis_plugin_sdk::HostHandler;
use letopis_plugin_sdk::protocol::NotifyParams;
use letopis_testkit::FakeClock;
use plugin_support::{SentChat, deps};

/// A sink that keeps what it was given.
#[derive(Default)]
struct Kept(Mutex<Vec<(String, String)>>);

#[async_trait]
impl NoticeSink for Kept {
    async fn deliver(&self, plugin: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((plugin.to_string(), text.to_string()));
        Ok(())
    }
}

/// With a sink, a notice goes to the sink as it is (no home-channel formatting) and not to
/// the chat, even when no home channel exists.
#[tokio::test]
async fn a_notice_goes_to_the_given_sink_not_the_home_channel() {
    let chat = Arc::new(SentChat::default());
    let d = deps(
        Arc::new(MemoryStore::new()),
        Arc::new(FakeClock::new()),
        chat.clone(),
        &[],
    );
    let sink = Arc::new(Kept::default());
    let calls =
        PluginCalls::with_sink("echo", false, d, Arc::new(Notices::default()), sink.clone());
    calls
        .notify(NotifyParams {
            text: "see @you *now*".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        *sink.0.lock().unwrap(),
        vec![("echo".to_string(), "see @you *now*".to_string())]
    );
    assert!(chat.sent().is_empty());
}

/// What a run needs, over the in-memory store: an approved echo plugin, its secret, a data dir.
struct Run {
    rig: plugin_support::Rig,
    env: RunEnv,
    sink: Arc<Kept>,
}

async fn run_rig() -> Run {
    let rig = plugin_support::rig(
        plugin_support::echo_secrets(),
        Arc::new(plugin_support::Quiet),
    )
    .await;
    let d = deps(
        rig.store.clone(),
        Arc::new(FakeClock::new()),
        Arc::new(SentChat::default()),
        &[],
    );
    let env = RunEnv {
        deps: d,
        plugins: plugin_support::echo_config(rig.root.path()),
        data_dir: rig.data.path().to_path_buf(),
        time_zone: "Europe/Sofia".into(),
        secrets: plugin_support::echo_secrets(),
    };
    Run {
        rig,
        env,
        sink: Arc::new(Kept::default()),
    }
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// `run echo hello a b` prints the command's output, the capture it added is stored, and the
/// plugin process is gone afterwards.
#[tokio::test]
async fn run_prints_the_output_stores_the_capture_and_ends_the_process() {
    let run = run_rig().await;
    let out = run_command(
        &run.env,
        "echo",
        "hello",
        args(&["a", "b"]),
        run.sink.clone(),
    )
    .await
    .unwrap();
    assert_eq!(out, "hello a b");
    let stored = run
        .env
        .deps
        .store
        .kv_get("plugin:capture:echo:hello")
        .await
        .unwrap();
    assert!(stored.is_some(), "the capture key is recorded");
    let pid = std::fs::read_to_string(run.rig.data.path().join("plugins/echo/pid")).unwrap();
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "process {pid} still exists"
    );
}

/// An undeclared command is refused before any process starts, and the error lists the
/// declared ones.
#[tokio::test]
async fn an_undeclared_command_lists_the_declared_ones() {
    let run = run_rig().await;
    let e = run_command(&run.env, "echo", "nope", Vec::new(), run.sink.clone())
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("`nope`") && text.contains("declares: hello"),
        "{text}"
    );
    assert!(
        !run.rig.data.path().join("plugins/echo").exists(),
        "no process was started"
    );
}

/// A plugin that is not approved as it is on disk is not run.
#[tokio::test]
async fn an_unapproved_or_changed_plugin_is_not_run() {
    let run = run_rig().await;
    // Change the manifest after the approval.
    let manifest = run.rig.root.path().join("echo/plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, format!("{text}\n# edited\n")).unwrap();
    let e = run_command(&run.env, "echo", "hello", Vec::new(), run.sink.clone())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("not approved"), "{e}");
    assert!(!run.rig.data.path().join("plugins/echo/pid").exists());
}
