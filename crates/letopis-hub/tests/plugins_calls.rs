//! What plugins ask of the hub: captures, notices and `/status`, with the
//! real echo plugin where a process makes the point and the handler directly where it does
//! not.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

mod plugin_support;

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::CaptureSource;
use letopis_core::chat::Command;
use letopis_core::item::Sensitivity;
use letopis_core::ports::CaptureRepo;
use letopis_engine::commands::Commands;
use letopis_hub::plugins::{
    NOTICE_CAP, Notices, PluginCalls, PluginState, PluginStatus, Supervisors,
};
use letopis_memory::MemoryStore;
use letopis_plugin_sdk::HostHandler;
use letopis_plugin_sdk::protocol::{CaptureAddParams, NotifyParams};
use letopis_testkit::FakeClock;
use plugin_support::{SentChat, deps, echo_secrets, rig, wait_for};
use serde_json::Map;

const T: Duration = Duration::from_secs(10);

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    chat: Arc<SentChat>,
    calls: Arc<PluginCalls>,
}

fn fixture(sensitive: bool, home: &[&str]) -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let chat = Arc::new(SentChat::default());
    let d = deps(store.clone(), clock.clone(), chat.clone(), home);
    let calls = Arc::new(PluginCalls::new(
        "echo",
        sensitive,
        d,
        Arc::new(Notices::default()),
    ));
    Fixture {
        store,
        clock,
        chat,
        calls,
    }
}

async fn all_captures(store: &MemoryStore) -> Vec<letopis_core::capture::Capture> {
    store
        .recent_captures("2000-01-01T00:00:00Z".parse().unwrap(), 100)
        .await
        .unwrap()
}

/// The echo `capture` job, run in the real process, files one `Plugin` capture on
/// `plugin:echo` at the `said_at` the plugin gave (the job's `now`), `Normal` for a manifest
/// without `sensitive`; and the same key again is a duplicate.
#[tokio::test]
async fn the_echo_capture_job_files_one_plugin_capture_with_its_said_at() {
    let f = fixture(false, &["dm"]);
    let rig = rig(echo_secrets(), f.calls.clone()).await;
    let supervisors = Supervisors::start(rig.shared.clone());
    wait_for("running", || {
        let r = rig.registry.clone();
        async move { r.state("echo") == Some(PluginState::Running) }
    })
    .await;
    let conn = rig.registry.connection("echo").unwrap();
    let said: Timestamp = "2026-11-02T08:30:00Z".parse().unwrap();
    conn.run_job("capture", said, T).await.unwrap();
    let captures = all_captures(&f.store).await;
    assert_eq!(captures.len(), 1);
    let c = &captures[0];
    assert_eq!(c.input.source, CaptureSource::Plugin);
    assert_eq!(c.input.channel.as_deref(), Some("plugin:echo"));
    assert_eq!(c.input.sensitivity, Sensitivity::Normal);
    assert_eq!(c.input.said_at, said);
    assert_eq!(c.input.reply_channel(), None);
    // The same key from the same plugin is not filed twice.
    conn.run_job("capture", said, T).await.unwrap();
    assert_eq!(all_captures(&f.store).await.len(), 1);
    supervisors.stop(Duration::from_secs(6)).await;
}

/// A manifest with `sensitive = true` files `Sensitive` captures; a repeated key answers
/// `duplicate: true` with the first capture's id.
#[tokio::test]
async fn sensitive_manifest_and_duplicate_keys() {
    let f = fixture(true, &["dm"]);
    let params = |key: &str| CaptureAddParams {
        key: key.into(),
        text: "a thing happened".into(),
        said_at: None,
    };
    let first = f.calls.capture_add(params("k1")).await.unwrap();
    assert!(!first.duplicate);
    let again = f.calls.capture_add(params("k1")).await.unwrap();
    assert!(again.duplicate);
    assert_eq!(again.capture, first.capture);
    let other = f.calls.capture_add(params("k2")).await.unwrap();
    assert!(!other.duplicate);
    let captures = all_captures(&f.store).await;
    assert_eq!(captures.len(), 2);
    assert!(
        captures
            .iter()
            .all(|c| c.input.sensitivity == Sensitivity::Sensitive)
    );
    // Another plugin's key space is its own.
    let d = deps(f.store.clone(), f.clock.clone(), f.chat.clone(), &["dm"]);
    let mail = PluginCalls::new("mail", false, d, Arc::new(Notices::default()));
    assert!(!mail.capture_add(params("k1")).await.unwrap().duplicate);
    // Text limits are the API's.
    let empty = CaptureAddParams {
        text: "  ".into(),
        ..params("k3")
    };
    assert!(f.calls.capture_add(empty).await.is_err());
}

/// Eleven notices inside an hour: ten reach the home channel as `**echo:** <text>`, the
/// eleventh is refused; an hour later one is accepted again.
#[tokio::test]
async fn the_eleventh_notice_in_an_hour_is_refused() {
    let f = fixture(false, &["dm"]);
    for i in 0..NOTICE_CAP {
        f.calls
            .notify(NotifyParams {
                text: format!("note *{i}*"),
            })
            .await
            .unwrap();
    }
    let refused = f
        .calls
        .notify(NotifyParams {
            text: "one more".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.message, "notice limit reached");
    let sent = f.chat.sent();
    assert_eq!(sent.len(), NOTICE_CAP);
    assert_eq!(sent[0].channel.0, "dm");
    assert_eq!(sent[0].text, "**echo:** note \\*0\\*");
    f.clock.advance(SignedDuration::from_mins(61));
    f.calls
        .notify(NotifyParams {
            text: "later".into(),
        })
        .await
        .unwrap();
}

/// No working home channel: JSON-RPC `-32000` "no home channel", for an empty list and for a
/// list whose channels all refuse.
#[tokio::test]
async fn a_notice_without_a_working_home_channel_is_an_error() {
    let none = fixture(false, &[]);
    let e = none
        .calls
        .notify(NotifyParams { text: "x".into() })
        .await
        .unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (-32000, "no home channel"));
    let down = fixture(false, &["dm"]);
    down.chat.fail("dm");
    let e = down
        .calls
        .notify(NotifyParams { text: "x".into() })
        .await
        .unwrap_err();
    assert_eq!(e.code, -32000);
    assert!(e.message.starts_with("no home channel"), "{}", e.message);
}

/// A notice from the real plugin process goes through `send_home`.
#[tokio::test]
async fn a_notice_from_the_echo_process_reaches_the_home_channel() {
    let f = fixture(false, &["dm"]);
    let rig = rig(echo_secrets(), f.calls.clone()).await;
    let supervisors = Supervisors::start(rig.shared.clone());
    wait_for("running", || {
        let r = rig.registry.clone();
        async move { r.state("echo") == Some(PluginState::Running) }
    })
    .await;
    let conn = rig.registry.connection("echo").unwrap();
    let mut args = Map::new();
    args.insert("text".into(), "hello owner".into());
    assert_eq!(conn.call_tool("notify", args, T).await.unwrap(), "notified");
    assert_eq!(f.chat.sent()[0].text, "**echo:** hello owner");
    supervisors.stop(Duration::from_secs(6)).await;
}

/// `/status` shows `plugin echo: running` for a running plugin.
#[tokio::test]
async fn status_shows_a_running_plugin() {
    let f = fixture(false, &["dm"]);
    let rig = rig(echo_secrets(), f.calls.clone()).await;
    let supervisors = Supervisors::start(rig.shared.clone());
    wait_for("running", || {
        let r = rig.registry.clone();
        async move { r.state("echo") == Some(PluginState::Running) }
    })
    .await;
    let d = deps(f.store.clone(), f.clock.clone(), f.chat.clone(), &["dm"]);
    let commands =
        Commands::new(d).with_status_source(Arc::new(PluginStatus::new(rig.registry.clone())));
    let reply = commands
        .run(&Command {
            name: "status".into(),
            options: vec![],
        })
        .await
        .unwrap();
    assert!(
        reply.text.contains("plugin echo: running"),
        "{}",
        reply.text
    );
    supervisors.stop(Duration::from_secs(6)).await;
}

/// A notice cannot ping or link: no `@x`, `<@`, `<#`, `<:` or `](` survives in the sent text.
#[tokio::test]
async fn a_notice_carries_no_live_mention_or_link() {
    let f = fixture(false, &["dm"]);
    for text in [
        "@everyone",
        "<@123>",
        "<@&5>",
        "<#9> <:e:1>",
        "[x](http://a)",
    ] {
        f.calls
            .notify(NotifyParams { text: text.into() })
            .await
            .unwrap();
    }
    for sent in f.chat.sent() {
        for live in ["@e", "@&", "<@", "<#", "<:", "](", "@1"] {
            assert!(!sent.text.contains(live), "{live:?} in {:?}", sent.text);
        }
    }
    assert!(f.chat.sent()[0].text.contains("everyone"));
}
