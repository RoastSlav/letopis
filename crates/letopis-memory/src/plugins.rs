//! Plugin approvals, in memory.

use async_trait::async_trait;
use letopis_core::error::StoreError;
use letopis_core::ports::{PluginApproval, PluginApprovalRepo};

use super::MemoryStore;

#[async_trait]
impl PluginApprovalRepo for MemoryStore {
    async fn put_plugin_approval(&self, approval: &PluginApproval) -> Result<(), StoreError> {
        self.lock()
            .plugin_approvals
            .insert(approval.name.clone(), approval.clone());
        Ok(())
    }

    async fn plugin_approval(&self, name: &str) -> Result<Option<PluginApproval>, StoreError> {
        Ok(self.lock().plugin_approvals.get(name).cloned())
    }

    async fn plugin_approvals(&self) -> Result<Vec<PluginApproval>, StoreError> {
        Ok(self.lock().plugin_approvals.values().cloned().collect())
    }
}
