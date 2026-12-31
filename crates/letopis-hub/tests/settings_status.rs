//! The settings status source over a store whose history read fails: the
//! "settings changed" line drops, the rest of the source still answers. The hub has no
//! tracing capture, so the log line itself is untested — only that the lines stay right.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code fails loudly on broken preconditions"
)]

use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::error::StoreError;
use letopis_core::ports::{SettingsRepo, StatusSource};
use letopis_core::settings::SettingsChange;
use letopis_hub::settings::SettingsReport;
use letopis_hub::settings_status::SettingsStatus;
use letopis_testkit::MemoryStore;
use serde_json::Value;
use uuid::Uuid;

/// A `SettingsRepo` over a memory store whose history read always fails.
struct BrokenHistory {
    store: MemoryStore,
}

#[async_trait]
impl SettingsRepo for BrokenHistory {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        self.store.settings_all().await
    }
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.store.set_section(section, value, by, at).await
    }
    async fn settings_history(&self, _limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        Err(StoreError::Backend("the history table is gone".to_string()))
    }
    async fn settings_change(&self, id: Uuid) -> Result<Option<SettingsChange>, StoreError> {
        self.store.settings_change(id).await
    }
    async fn undo_setting(
        &self,
        id: Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.store.undo_setting(id, by, at).await
    }
}

/// The fixed "now" of the test (the source takes its start as an argument).
fn base() -> Timestamp {
    letopis_testkit::fixtures::ts("2026-12-19T12:00:00Z")
}

/// A failed history read drops only the "settings changed" line: the source still
/// answers with its section count. The log line itself is untested — the hub has no
/// tracing capture.
#[tokio::test]
async fn settings_status_logs_a_failed_history_read() {
    // A change newer than the start would add the apply line; with the history read
    // failing, the line must stay dropped.
    let store = Arc::new(BrokenHistory {
        store: MemoryStore::new(),
    });
    store
        .set_section(
            "schedule",
            Some(serde_json::json!({"morning": "07:00"})),
            "test",
            base().checked_add(SignedDuration::from_secs(60)).unwrap(),
        )
        .await
        .unwrap();
    let report = SettingsReport {
        db_sections: vec!["schedule".to_string()],
        fallback: None,
    };
    let source = SettingsStatus::new(report, store, base());

    let lines = source.status_lines().await;

    assert_eq!(
        lines,
        vec!["settings: 1 section from the database".to_string()]
    );
    assert!(
        !lines.iter().any(|l| l.contains("settings changed")),
        "the changed line stays dropped: {lines:?}"
    );
}
