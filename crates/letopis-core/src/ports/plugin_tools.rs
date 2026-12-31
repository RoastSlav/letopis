//! The plugin tools port: what Bayun may ask of the plugins' read-only tools.

use std::collections::BTreeMap;

use async_trait::async_trait;

/// One tool a plugin declares in its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToolInfo {
    /// The plugin's name.
    pub plugin: String,
    /// The tool's name inside the plugin.
    pub tool: String,
    /// One line about what the tool does.
    pub description: String,
    /// The tool's arguments: name to one-line description.
    pub params: BTreeMap<String, String>,
    /// Whether the plugin's data is sensitive (its output must never reach an untrusted
    /// model).
    pub sensitive: bool,
}

/// Why a plugin tool call gave no text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PluginCallError {
    /// The plugin is not running.
    #[error("the {0} plugin is not running")]
    NotRunning(String),
    /// There is no such plugin.
    #[error("unknown plugin {0}")]
    UnknownPlugin(String),
    /// The plugin has no such tool.
    #[error("unknown plugin tool {0}")]
    UnknownTool(String),
    /// The tool (or the call) failed; the text is one line for the caller.
    #[error("{0}")]
    Failed(String),
    /// The plugin did not answer in time.
    #[error("the plugin tool timed out")]
    Timeout,
}

/// The plugins' tools, as Bayun and the API see them.
#[async_trait]
pub trait PluginTools: Send + Sync {
    /// The tools of every enabled and approved plugin, running or not.
    fn list(&self) -> Vec<PluginToolInfo>;

    /// Whether `plugin` is running now (so a call can reach it). The default `true` is for
    /// fakes only; a real implementation must override it.
    fn running(&self, _plugin: &str) -> bool {
        true
    }

    /// Calls `tool` of `plugin` with `args` (a JSON object).
    ///
    /// # Errors
    ///
    /// [`PluginCallError`] when the plugin is not running, has no such tool, fails or does
    /// not answer in time.
    async fn call(
        &self,
        plugin: &str,
        tool: &str,
        args: serde_json::Value,
    ) -> Result<String, PluginCallError>;
}
