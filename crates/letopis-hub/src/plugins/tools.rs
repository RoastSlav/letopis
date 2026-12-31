//! The plugins' read-only tools for Bayun: the declared tools of the approved
//! plugins, and calls into the running ones.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use letopis_core::ports::{PluginCallError, PluginToolInfo, PluginTools};
use letopis_plugin_sdk::HostError;
use serde_json::Value;

use super::registry::{PluginRegistry, PluginState};

/// How long a plugin tool may take in production.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// The most bytes of a tool's text that are kept in production.
pub const TOOL_MAX_BYTES: usize = 16 * 1024;

/// [`PluginTools`] over the registry.
pub struct HubPluginTools {
    registry: Arc<PluginRegistry>,
    timeout: Duration,
    max_bytes: usize,
}

impl HubPluginTools {
    /// Tools over `registry`; a call waits `timeout` and its text is cut at `max_bytes`.
    pub fn new(registry: Arc<PluginRegistry>, timeout: Duration, max_bytes: usize) -> Self {
        Self {
            registry,
            timeout,
            max_bytes,
        }
    }

    /// The production limits ([`TOOL_TIMEOUT`], [`TOOL_MAX_BYTES`]).
    pub fn standard(registry: Arc<PluginRegistry>) -> Self {
        Self::new(registry, TOOL_TIMEOUT, TOOL_MAX_BYTES)
    }

    /// `text` cut to at most `max_bytes` on a character boundary, with `[cut]` after it.
    fn cut(&self, mut text: String) -> String {
        if text.len() <= self.max_bytes {
            return text;
        }
        let mut end = self.max_bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[cut]");
        text
    }
}

#[async_trait]
impl PluginTools for HubPluginTools {
    fn list(&self) -> Vec<PluginToolInfo> {
        let mut out = Vec::new();
        for name in self.registry.names() {
            let usable = !matches!(
                self.registry.state(&name),
                None | Some(
                    PluginState::NotApproved
                        | PluginState::Skipped(_)
                        | PluginState::MissingSecret(_)
                )
            );
            let Some(manifest) = self.registry.manifest(&name).filter(|_| usable) else {
                continue;
            };
            for tool in manifest.tools {
                out.push(PluginToolInfo {
                    plugin: name.clone(),
                    tool: tool.name,
                    description: tool.description,
                    params: tool.params,
                    sensitive: manifest.sensitive,
                });
            }
        }
        out
    }

    fn running(&self, plugin: &str) -> bool {
        self.registry.state(plugin) == Some(PluginState::Running)
    }

    async fn call(&self, plugin: &str, tool: &str, args: Value) -> Result<String, PluginCallError> {
        let Some(manifest) = self.registry.manifest(plugin) else {
            return Err(PluginCallError::UnknownPlugin(plugin.to_string()));
        };
        if !manifest.tools.iter().any(|t| t.name == tool) {
            return Err(PluginCallError::UnknownTool(format!("{plugin}/{tool}")));
        }
        let Value::Object(args) = args else {
            return Err(PluginCallError::Failed("args must be a JSON object".into()));
        };
        let connection = self
            .registry
            .connection(plugin)
            .filter(|_| self.registry.state(plugin) == Some(PluginState::Running))
            .ok_or_else(|| PluginCallError::NotRunning(plugin.to_string()))?;
        match connection.call_tool(tool, args, self.timeout).await {
            Ok(text) => Ok(self.cut(text)),
            Err(HostError::Timeout) => Err(PluginCallError::Timeout),
            Err(HostError::Closed) => Err(PluginCallError::NotRunning(plugin.to_string())),
            Err(HostError::Remote { message, .. }) => Err(PluginCallError::Failed(message)),
            Err(HostError::Protocol(message)) => Err(PluginCallError::Failed(message)),
        }
    }
}
