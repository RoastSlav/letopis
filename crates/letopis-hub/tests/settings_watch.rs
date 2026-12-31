//! The restart watcher over the memory store, with a 10 ms poll.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use letopis_core::ports::KvStore;
use letopis_hub::settings_ops::RESTART_REQUESTED_KEY;
use letopis_hub::settings_watch;
use letopis_testkit::MemoryStore;
use serde_json::Value;

const TICK: Duration = Duration::from_millis(10);

/// The fixed "now" of these tests (the code under test takes its times as arguments).
fn base() -> Timestamp {
    letopis_testkit::fixtures::ts("2026-12-19T12:00:00Z")
}

async fn flag(store: &MemoryStore, at: Timestamp) {
    store
        .kv_set(RESTART_REQUESTED_KEY, &Value::String(at.to_string()))
        .await
        .unwrap();
}

/// A flag newer than the start ends the task and is removed.
#[tokio::test]
async fn a_new_flag_ends_the_task_and_is_deleted() {
    let store = MemoryStore::new();
    let started = base();
    flag(
        &store,
        started.checked_add(SignedDuration::from_secs(5)).unwrap(),
    )
    .await;

    let done = tokio::time::timeout(
        Duration::from_secs(5),
        settings_watch::run(&store, started, TICK, std::future::pending()),
    )
    .await
    .expect("the watcher should return on its own");

    assert!(done.is_ok());
    assert!(store.kv_get(RESTART_REQUESTED_KEY).await.unwrap().is_none());
}

/// A flag from before the start is deleted and the task keeps running until shutdown.
#[tokio::test]
async fn an_old_flag_is_deleted_and_the_task_keeps_running() {
    let store = MemoryStore::new();
    let started = base();
    flag(
        &store,
        started.checked_sub(SignedDuration::from_secs(60)).unwrap(),
    )
    .await;

    let stop = tokio::time::sleep(Duration::from_millis(300));
    let run = settings_watch::run(&store, started, TICK, stop);
    // It must still be running when the shutdown fires, not have exited earlier: a restart
    // would return long before 300 ms.
    let began = std::time::Instant::now();
    run.await.unwrap();

    assert!(began.elapsed() >= Duration::from_millis(250));
    assert!(store.kv_get(RESTART_REQUESTED_KEY).await.unwrap().is_none());
}

/// No flag: the task runs until shutdown.
#[tokio::test]
async fn no_flag_runs_until_shutdown() {
    let store = MemoryStore::new();
    let began = std::time::Instant::now();
    let stop = tokio::time::sleep(Duration::from_millis(200));
    settings_watch::run(&store, base(), TICK, stop)
        .await
        .unwrap();
    assert!(began.elapsed() >= Duration::from_millis(150));
}

mod status {
    use std::sync::Arc;

    use jiff::SignedDuration;
    use letopis_core::ports::{SettingsRepo, StatusSource};
    use letopis_hub::settings::SettingsReport;
    use letopis_hub::settings_status::SettingsStatus;
    use letopis_testkit::MemoryStore;
    use serde_json::json;

    use super::base;

    fn report(sections: &[&str], fallback: Option<&str>) -> SettingsReport {
        SettingsReport {
            db_sections: sections.iter().map(|s| (*s).to_string()).collect(),
            fallback: fallback.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn counts_the_database_sections() {
        let source = SettingsStatus::new(
            report(&["schedule", "dreaming"], None),
            Arc::new(MemoryStore::new()),
            base(),
        );
        assert_eq!(
            source.status_lines().await,
            vec!["settings: 2 sections from the database".to_string()]
        );
    }

    #[tokio::test]
    async fn a_fallback_adds_the_warning_with_its_reason() {
        let source = SettingsStatus::new(
            report(&["schedule"], Some("schedule.morning is not a time")),
            Arc::new(MemoryStore::new()),
            base(),
        );
        let lines = source.status_lines().await;
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with('⚠') && l.contains("schedule.morning is not a time")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn a_change_after_the_start_adds_the_apply_line() {
        let store = Arc::new(MemoryStore::new());
        let started = base().checked_sub(SignedDuration::from_secs(60)).unwrap();
        let fresh = SettingsStatus::new(report(&[], None), store.clone(), started);
        assert_eq!(fresh.status_lines().await.len(), 1);

        store
            .set_section(
                "schedule",
                Some(json!({"morning": "07:00"})),
                "test",
                base(),
            )
            .await
            .unwrap();

        let lines = fresh.status_lines().await;
        assert!(
            lines
                .iter()
                .any(|l| l.contains("changed since start — /settings apply")),
            "{lines:?}"
        );
        // A change older than the start does not count.
        let later = SettingsStatus::new(
            report(&[], None),
            store,
            base().checked_add(SignedDuration::from_secs(60)).unwrap(),
        );
        assert_eq!(later.status_lines().await.len(), 1);
    }

    /// the web's lines name the restart and never the
    /// command; the chat's lines stay byte for byte.
    #[tokio::test]
    async fn the_web_lines_name_the_restart_and_the_chat_keeps_its_command() {
        let store = Arc::new(MemoryStore::new());
        let started = base().checked_sub(SignedDuration::from_secs(60)).unwrap();
        let source = SettingsStatus::new(report(&[], None), store.clone(), started);
        store
            .set_section(
                "schedule",
                Some(json!({"morning": "07:00"})),
                "test",
                base(),
            )
            .await
            .unwrap();
        let web = source.web_status_lines().await;
        assert!(
            web.iter()
                .any(|l| { l == "settings changed since start; they take effect after a restart" }),
            "{web:?}"
        );
        assert!(!web.iter().any(|l| l.contains("settings apply")), "{web:?}");
        let chat = source.status_lines().await;
        assert!(
            chat.iter()
                .any(|l| l.contains("changed since start — /settings apply")),
            "{chat:?}"
        );
    }
}
