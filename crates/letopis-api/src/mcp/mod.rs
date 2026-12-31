//! The MCP server at `/mcp`: the same engine reads and writes as the JSON API, offered
//! as tools to Hermes and any other MCP client. The route sits behind the API's bearer-token
//! middleware, so the calling [`ApiClient`] is in the request parts every tool call carries.

mod plugin_tools;
mod render;
mod tools;
mod write_tools;

use std::sync::Arc;

use axum::http::request::Parts;
use letopis_core::api_client::{ApiCall, ApiClient, Scope};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, tool_handler};
use tracing::warn;

use crate::ApiState;

/// What a tool says when its request was wrong or its target is missing: logged with this
/// status, shown to the model as a tool error.
pub(crate) struct Failure {
    pub(crate) status: u16,
    pub(crate) text: String,
}

impl Failure {
    pub(crate) fn bad(text: impl Into<String>) -> Self {
        Self {
            status: 400,
            text: text.into(),
        }
    }

    pub(crate) fn not_found(text: impl Into<String>) -> Self {
        Self {
            status: 404,
            text: text.into(),
        }
    }

    /// The client lacks the scope the tool needs.
    pub(crate) fn forbidden(scope: &Scope) -> Self {
        Self {
            status: 403,
            text: format!("forbidden: needs scope {scope}"),
        }
    }

    /// A failure on our side: the cause is logged, the model sees a plain message.
    pub(crate) fn internal(context: &str, cause: impl std::fmt::Display) -> Self {
        warn!("mcp: {context} failed: {cause}");
        Self {
            status: 500,
            text: "Letopis could not do that right now".into(),
        }
    }
}

/// A tool's answer: the text and how many results it holds (for the call log).
pub(crate) type Answer = Result<(String, u32), Failure>;

/// The MCP server: one per session, all over the same API state.
#[derive(Clone)]
pub(crate) struct LetopisMcp {
    pub(crate) state: ApiState,
    tool_router: ToolRouter<Self>,
}

impl LetopisMcp {
    fn new(state: ApiState) -> Self {
        Self {
            state,
            tool_router: Self::read_router() + Self::write_router() + Self::plugin_router(),
        }
    }

    /// The client the auth middleware put in this request's parts.
    pub(crate) fn caller(parts: &Parts) -> Result<ApiClient, String> {
        parts
            .extensions
            .get::<ApiClient>()
            .cloned()
            .ok_or_else(|| "not authenticated".to_string())
    }

    /// [`Self::caller`], and the client must hold `scope`: otherwise the call is logged as a 403
    /// and the tool error says which scope it needs.
    pub(crate) async fn caller_with(
        &self,
        parts: &Parts,
        tool: &str,
        scope: Scope,
    ) -> Result<ApiClient, String> {
        let client = Self::caller(parts)?;
        if client.has_scope(&scope) {
            return Ok(client);
        }
        let denied: Answer = Err(Failure::forbidden(&scope));
        Err(self
            .finish(tool, &client, denied)
            .await
            .err()
            .unwrap_or_default())
    }

    /// Records the tool call as `mcp:{tool}` in the call log and turns the answer into what
    /// the transport returns: the text, or a tool error with a short message.
    pub(crate) async fn finish(
        &self,
        tool: &str,
        client: &ApiClient,
        answer: Answer,
    ) -> Result<String, String> {
        let (status, results) = match &answer {
            Ok((_, count)) => (200, *count),
            Err(failure) => (failure.status, 0),
        };
        let call = ApiCall {
            client: client.id,
            at: self.state.deps.clock.now(),
            endpoint: format!("mcp:{tool}"),
            status,
            results,
        };
        if let Err(e) = self.state.deps.store.record_api_call(&call).await {
            warn!("mcp: could not log a call to {tool}: {e}");
        }
        answer.map(|(text, _)| text).map_err(|f| f.text)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LetopisMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("letopis", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "These tools read and add to the owner's personal memory (Letopis): what they \
                 have told it, their pages, what is coming up.",
            )
    }
}

/// The MCP service for this state: sessions kept in memory, `Host` checked against the
/// configured names, every stream ended when the state's shutdown token is cancelled.
pub(crate) fn service(state: &ApiState) -> StreamableHttpService<LetopisMcp, LocalSessionManager> {
    let mut config =
        StreamableHttpServerConfig::default().with_cancellation_token(state.shutdown.clone());
    if let Some(hosts) = &state.allowed_hosts {
        config = config.with_allowed_hosts(hosts.clone());
    }
    let state = state.clone();
    StreamableHttpService::new(
        move || Ok(LetopisMcp::new(state.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}
