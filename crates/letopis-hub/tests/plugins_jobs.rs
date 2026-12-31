//! The plugin job handler: an in-test plugin over `tokio::io::duplex` behind a
//! real `Connection` in the registry, the in-memory store.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

mod plugin_support;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::ids::JobId;
use letopis_core::job::{Job, JobKind};
use letopis_core::ports::{KvStore, StatusSource};
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_hub::plugins::{PluginJob, PluginRegistry, PluginStatus, last_job_key};
use letopis_plugin_sdk::protocol::InitializeParams;
use letopis_plugin_sdk::{Connection, HostHandle, Info, Plugin, PluginError, serve};
use letopis_testkit::FakeClock;
use plugin_support::{Quiet, SentChat, deps, rig};

const T: Duration = Duration::from_secs(10);

/// Answers `ok` with a long summary and fails everything else.
struct Scripted;

#[async_trait]
impl Plugin for Scripted {
    async fn initialize(
        &mut self,
        init: InitializeParams,
        _: HostHandle,
    ) -> Result<Info, PluginError> {
        Ok(Info {
            name: init.plugin,
            version: "0".into(),
        })
    }
    async fn run_job(&self, job: &str, _: Timestamp) -> Result<String, PluginError> {
        match job {
            "ok" => Ok("synced ".to_string() + &"x".repeat(100)),
            other => Err(PluginError::failure(format!("{other} broke"))),
        }
    }
}

struct Rig {
    handler: PluginJob,
    registry: Arc<PluginRegistry>,
    store: Arc<letopis_memory::MemoryStore>,
    clock: Arc<FakeClock>,
    _rig: plugin_support::Rig,
}

/// The `echo` registry entry with no connection yet; `connect` gives it the scripted plugin.
async fn setup() -> Rig {
    let r = rig(plugin_support::echo_secrets(), Arc::new(Quiet)).await;
    let clock = Arc::new(FakeClock::at("2026-12-19T12:00:00Z".parse().unwrap()));
    let d = deps(
        r.store.clone(),
        clock.clone(),
        Arc::new(SentChat::default()),
        &[],
    );
    Rig {
        handler: PluginJob::new(r.registry.clone(), d),
        registry: r.registry.clone(),
        store: r.store.clone(),
        clock,
        _rig: r,
    }
}

async fn connect(rig: &Rig) {
    let (host_w, plugin_r) = tokio::io::duplex(64 * 1024);
    let (plugin_w, host_r) = tokio::io::duplex(64 * 1024);
    tokio::spawn(serve(Scripted, plugin_r, plugin_w));
    let conn = Connection::new(host_r, host_w, Arc::new(Quiet));
    conn.initialize(
        InitializeParams {
            protocol: 1,
            plugin: "echo".into(),
            config: serde_json::Map::new(),
            secrets: Default::default(),
            data_dir: "/".into(),
            time_zone: "UTC".into(),
            now: rig.clock_now(),
        },
        T,
    )
    .await
    .unwrap();
    rig.registry.set_connection("echo", Some(conn));
}

impl Rig {
    fn clock_now(&self) -> Timestamp {
        use letopis_core::ports::Clock;
        self.clock.now()
    }
}

fn job(name: &str, slot_start: Timestamp) -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::plugin_job(),
        payload: serde_json::json!({"plugin": "echo", "job": name, "slot_start": slot_start}),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    }
}

/// A running plugin's summary is stored under `plugin:last_job:echo:ok`, and `/status` shows
/// the line with the summary cut to 80 characters.
#[tokio::test]
async fn a_job_result_is_stored_and_shown_in_status() {
    let r = setup().await;
    connect(&r).await;
    r.handler.run(&job("ok", r.clock_now())).await.unwrap();
    let stored = r
        .store
        .kv_get(&last_job_key("echo", "ok"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["ok"], true);
    assert!(
        stored["summary"]
            .as_str()
            .unwrap()
            .starts_with("synced xxx")
    );
    assert!(stored["at"].is_string());
    let status = PluginStatus::new(r.registry.clone())
        .with_last_runs(r.store.clone(), jiff::tz::TimeZone::UTC);
    let lines = status.status_lines().await;
    let line = lines
        .iter()
        .find(|l| l.starts_with("plugin echo ok:"))
        .unwrap();
    assert!(
        line.starts_with("plugin echo ok: ok 12:00 — synced xxx"),
        "{line}"
    );
    assert_eq!(
        line.chars().count(),
        "plugin echo ok: ok 12:00 — ".chars().count() + 81
    );
    assert!(line.ends_with('…'));
}

/// A remote error is a retry, and the failure is stored for `/status`.
#[tokio::test]
async fn a_remote_error_is_a_retry() {
    let r = setup().await;
    connect(&r).await;
    let outcome = r.handler.run(&job("boom", r.clock_now())).await;
    assert_eq!(outcome, Err(JobFailure::Retry("boom broke".into())));
    let stored = r
        .store
        .kv_get(&last_job_key("echo", "boom"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["ok"], false);
    assert_eq!(stored["summary"], "boom broke");
}

/// Not running: wait a minute while the slot is fresh, give up once it is over 10 minutes
/// old.
#[tokio::test]
async fn a_plugin_that_is_not_running_waits_then_the_slot_is_given_up() {
    let r = setup().await;
    let now = r.clock_now();
    assert_eq!(
        r.handler.run(&job("ok", now)).await,
        Err(JobFailure::Wait(now + SignedDuration::from_mins(1)))
    );
    let old = now - SignedDuration::from_mins(11);
    assert!(matches!(
        r.handler.run(&job("ok", old)).await,
        Err(JobFailure::GiveUp(_))
    ));
    assert!(
        r.store
            .kv_get(&last_job_key("echo", "ok"))
            .await
            .unwrap()
            .is_none()
    );
}
