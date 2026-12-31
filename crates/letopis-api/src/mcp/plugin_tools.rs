//! The plugin tools over MCP: the same list and the same checks as the API.

use axum::http::request::Parts;
use letopis_core::api_client::Scope;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::JsonSchema;
use rmcp::{tool, tool_router};
use serde::Deserialize;
use serde_json::Value;

use super::{Answer, Failure, LetopisMcp};
use crate::plugin_tools::{call_tool, visible};

/// Which plugin tool to call, and with what.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
pub(crate) struct PluginCallParams {
    /// The plugin's name, as `letopis_plugin_tools` lists it.
    plugin: String,
    /// The tool's name inside the plugin.
    tool: String,
    /// The tool's arguments, a JSON object (`{}` when it takes none).
    #[serde(default)]
    args: Option<Value>,
}

#[tool_router(router = plugin_router, vis = "pub(super)")]
impl LetopisMcp {
    /// Lists the plugin tools this client may call.
    #[tool(
        description = "List the tools of the owner's plugins (data sources such as a bank) that this client may call with letopis_plugin_call: one line each with the plugin, the tool, its arguments and whether the plugin runs."
    )]
    async fn letopis_plugin_tools(
        &self,
        Extension(parts): Extension<Parts>,
    ) -> Result<String, String> {
        let client = self
            .caller_with(&parts, "letopis_plugin_tools", Scope::Read)
            .await?;
        let lines: Vec<String> = visible(&self.state, &client)
            .into_iter()
            .map(|(info, running)| {
                let params = info
                    .params
                    .iter()
                    .map(|(name, what)| format!("{name}: {what}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let state = if running { "" } else { " [not running]" };
                format!(
                    "{}/{}({params}): {}{state}",
                    info.plugin, info.tool, info.description
                )
            })
            .collect();
        let text = if lines.is_empty() {
            "no plugin tools are available to this client".to_string()
        } else {
            lines.join("\n")
        };
        let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        self.finish("letopis_plugin_tools", &client, Ok((text, count)))
            .await
    }

    /// Calls one plugin tool.
    #[tool(
        description = "Call a read-only tool of one of the owner's plugins and get its text. The client needs the plugin's scope; a sensitive plugin needs a trusted client."
    )]
    async fn letopis_plugin_call(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<PluginCallParams>,
    ) -> Result<String, String> {
        let scope = Scope::Plugin(params.plugin.clone());
        let client = self
            .caller_with(&parts, "letopis_plugin_call", scope)
            .await?;
        let args = params.args.unwrap_or_else(|| serde_json::json!({}));
        let answer: Answer = if args.is_object() {
            call_tool(&self.state, &client, &params.plugin, &params.tool, args)
                .await
                .map(|text| (text, 1))
                .map_err(|e| Failure {
                    status: e.status().as_u16(),
                    text: e.to_string(),
                })
        } else {
            Err(Failure::bad("args must be a JSON object"))
        };
        self.finish("letopis_plugin_call", &client, answer).await
    }
}
