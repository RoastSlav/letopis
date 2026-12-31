//! The settings port.

use crate::error::StoreError;
use crate::settings::SettingsChange;
use async_trait::async_trait;
use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

/// Settings, one JSON object per top-level section, with a history row for every change.
#[async_trait]
pub trait SettingsRepo: Send + Sync {
    /// Every stored section with its value, sorted by section.
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError>;
    /// Sets a section (`None` removes it) and logs the change in one transaction; `before` is
    /// the value stored at that moment. A value that is not a JSON object is
    /// [`StoreError::Invalid`] and writes nothing. Setting the same value again still logs.
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError>;
    /// The latest changes, newest first, at most `limit`.
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError>;
    /// One logged change.
    async fn settings_change(&self, id: Uuid) -> Result<Option<SettingsChange>, StoreError>;
    /// Restores the `before` of a change and logs a new change with `undoes` set. An unknown id
    /// is [`StoreError::NotFound`]; when the section no longer holds that change's `after` (it
    /// changed since, or the change was already undone) it is [`StoreError::Conflict`].
    async fn undo_setting(
        &self,
        id: Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError>;
}
