//! Settings sections and their change history, in memory.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ports::SettingsRepo;
use letopis_core::settings::{SettingsChange, check_section_value, new_change_id};
use serde_json::Value;
use uuid::Uuid;

use super::{MemoryStore, State};

/// Writes the section and logs the change; the caller holds the lock.
fn write(
    state: &mut State,
    section: &str,
    value: Option<Value>,
    by: &str,
    at: Timestamp,
    undoes: Option<Uuid>,
) -> SettingsChange {
    let before = match &value {
        Some(v) => state.settings.insert(section.to_string(), v.clone()),
        None => state.settings.remove(section),
    };
    let change = SettingsChange {
        id: new_change_id(),
        section: section.to_string(),
        before,
        after: value,
        at,
        by: by.to_string(),
        undoes,
    };
    state.settings_history.push(change.clone());
    change
}

#[async_trait]
impl SettingsRepo for MemoryStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        Ok(self
            .lock()
            .settings
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }

    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        check_section_value(section, value.as_ref())?;
        Ok(write(&mut self.lock(), section, value, by, at, None))
    }

    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        let mut all: Vec<SettingsChange> =
            self.lock().settings_history.iter().rev().cloned().collect();
        // Stable: changes at the same instant keep newest-recorded first.
        all.sort_by_key(|c| std::cmp::Reverse(c.at));
        all.truncate(limit as usize);
        Ok(all)
    }

    async fn settings_change(&self, id: Uuid) -> Result<Option<SettingsChange>, StoreError> {
        Ok(self
            .lock()
            .settings_history
            .iter()
            .find(|c| c.id == id)
            .cloned())
    }

    async fn undo_setting(
        &self,
        id: Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        let mut state = self.lock();
        let Some(target) = state.settings_history.iter().find(|c| c.id == id).cloned() else {
            return Err(StoreError::NotFound(format!("settings change {id}")));
        };
        if state.settings.get(&target.section) != target.after.as_ref() {
            return Err(StoreError::Conflict(format!(
                "section {} changed since that change",
                target.section
            )));
        }
        Ok(write(
            &mut state,
            &target.section,
            target.before,
            by,
            at,
            Some(id),
        ))
    }
}
