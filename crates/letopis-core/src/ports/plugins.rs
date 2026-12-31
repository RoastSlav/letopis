//! The plugin approvals port.

use crate::error::StoreError;
use async_trait::async_trait;
use jiff::Timestamp;

/// The user's approval of one plugin binary: its name and the SHA-256 of the file that was
/// approved. A plugin starts only while its binary still has this hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginApproval {
    /// The plugin's name (its directory and manifest name).
    pub name: String,
    /// Lowercase hex SHA-256 of the approved `command[0]` file.
    pub sha256: String,
    /// When it was approved.
    pub approved_at: Timestamp,
}

/// Which plugin binaries the user approved.
#[async_trait]
pub trait PluginApprovalRepo: Send + Sync {
    /// Records an approval, replacing the one of the same name (the new hash and time).
    async fn put_plugin_approval(&self, approval: &PluginApproval) -> Result<(), StoreError>;
    /// The approval of one plugin.
    async fn plugin_approval(&self, name: &str) -> Result<Option<PluginApproval>, StoreError>;
    /// Every approval, sorted by name.
    async fn plugin_approvals(&self) -> Result<Vec<PluginApproval>, StoreError>;
}
