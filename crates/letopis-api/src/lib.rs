//! The Letopis HTTP API: the server shell every endpoint hangs off. Every route but
//! `GET /v1/health` needs a client's bearer token; every authenticated call is logged to
//! the store's call log. The same door also serves the MCP tools at `/mcp`. The hub
//! binds the listener and runs [`serve`].

mod agenda;
mod auth;
mod captures;
mod collect;
mod error;
mod mcp;
mod pages;
mod plugin_tools;
mod reads;
mod routes;
mod turns;
mod voice;

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use letopis_core::api_client::Scope;
use letopis_core::ports::PluginTools;
use letopis_engine::deps::Deps;
use tokio_util::sync::CancellationToken;

pub use auth::ResultCount;
pub use error::ApiError;

/// The most bytes a request body may hold (256 KiB).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// The most bytes the `/v1/collect` body may hold (2 MiB): the collector sends batches
/// of up to 500 records. This route alone carries its own limit.
pub const COLLECT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// The most bytes a `/v1/voice` body may hold (12 MiB): one voice recording from the
/// desktop push-to-talk helper. This route alone carries its own limit.
pub const VOICE_MAX_BODY_BYTES: usize = 12 * 1024 * 1024;

/// The recall floor when the config sets none (the same value as the config's default).
pub const DEFAULT_RECALL_FLOOR: f32 = 0.55;

/// The session idle time when the config sets none (the same value as the config's default).
pub const DEFAULT_SESSION_IDLE_MINUTES: u32 = 15;

/// What every handler shares: the engine's dependencies.
#[derive(Clone)]
pub struct ApiState {
    pub(crate) deps: Deps,
    pub(crate) recall_floor: f32,
    pub(crate) session_idle_minutes: u32,
    pub(crate) allowed_hosts: Option<Vec<String>>,
    /// The plugins' tools; `None` when the hub runs none.
    pub(crate) plugin_tools: Option<Arc<dyn PluginTools>>,
    /// Cancelled when the server shuts down, so open MCP streams end.
    pub(crate) shutdown: CancellationToken,
}

impl ApiState {
    /// State over these dependencies.
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            recall_floor: DEFAULT_RECALL_FLOOR,
            session_idle_minutes: DEFAULT_SESSION_IDLE_MINUTES,
            allowed_hosts: None,
            plugin_tools: None,
            shutdown: CancellationToken::new(),
        }
    }

    /// The same state with this recall floor: the lowest cosine similarity an item needs
    /// to be recalled unasked.
    #[must_use]
    pub fn with_recall_floor(mut self, floor: f32) -> Self {
        self.recall_floor = floor;
        self
    }

    /// The same state with this session idle time: the quiet minutes after which an
    /// assistant session's owner messages are filed.
    #[must_use]
    pub fn with_session_idle_minutes(mut self, minutes: u32) -> Self {
        self.session_idle_minutes = minutes;
        self
    }

    /// The same state offering these plugin tools over the API and MCP.
    #[must_use]
    pub fn with_plugin_tools(mut self, tools: Arc<dyn PluginTools>) -> Self {
        self.plugin_tools = Some(tools);
        self
    }

    /// The same state with these `Host` values accepted at `/mcp` (hostnames or
    /// `host:port`). `None` keeps the MCP library's default, the loopback names.
    #[must_use]
    pub fn with_allowed_hosts(mut self, hosts: Option<Vec<String>>) -> Self {
        self.allowed_hosts = hosts;
        self
    }
}

/// The API router: health is open, everything else (unknown paths included) needs a token.
/// Body limits are per route group: the normal routes keep 256 KiB, `/v1/collect` carries
/// its own 2 MiB and `/v1/voice` its own 12 MiB.
pub fn router(state: ApiState) -> Router {
    let guard = |scope| from_fn_with_state(scope, auth::require);
    let reads = Router::new()
        .route("/v1/recall", post(reads::recall))
        .route("/v1/search", get(reads::search))
        .route("/v1/history", get(reads::history))
        .route("/v1/items/{id}", get(reads::item))
        .route("/v1/upcoming", get(agenda::upcoming))
        .route("/v1/profile", get(agenda::profile))
        .route("/v1/pages", get(pages::list))
        .route("/v1/pages/me", get(pages::me))
        .route("/v1/pages/{id}", get(pages::one))
        .route("/v1/plugins/tools", get(plugin_tools::list))
        .route_layer(guard(Scope::Read));
    let writes = Router::new()
        .route("/v1/captures", post(captures::create))
        .route("/v1/captures/{id}", get(captures::one))
        .route("/v1/memory-writes", post(captures::memory_write))
        .route("/v1/turns", post(turns::create))
        .route("/v1/sessions/end", post(turns::end))
        .route_layer(guard(Scope::Write));
    // `/v1/collect`: the collector's batch endpoint, its own sub-router. The
    // `collect` scope guard and the 2 MiB body buffering sit inside `authenticate`, so a
    // caller without a token or without the scope is refused before its body is read.
    let collect = Router::new()
        .route("/v1/collect", post(collect::create))
        .route("/v1/collect/settings", get(collect::settings))
        .route_layer(from_fn_with_state(COLLECT_MAX_BODY_BYTES, auth::limit_body))
        .route_layer(guard(Scope::Collect))
        .method_not_allowed_fallback(routes::method_not_allowed)
        .layer(DefaultBodyLimit::max(COLLECT_MAX_BODY_BYTES))
        .layer(from_fn_with_state(state.clone(), auth::authenticate))
        .with_state(state.clone());
    // `/v1/voice`: the desktop helper's recording and status endpoints,
    // their own sub-router. Like `/v1/collect`, the `voice` scope guard and the body
    // buffering sit inside `authenticate`, so a caller without a token or without the
    // scope is refused before its body is read.
    let voice = Router::new()
        .route("/v1/voice", post(voice::send))
        .route("/v1/voice/{capture}", get(voice::status))
        .route_layer(from_fn_with_state(VOICE_MAX_BODY_BYTES, auth::limit_body))
        .route_layer(guard(Scope::Voice))
        .method_not_allowed_fallback(routes::method_not_allowed)
        .layer(DefaultBodyLimit::max(VOICE_MAX_BODY_BYTES))
        .layer(from_fn_with_state(state.clone(), auth::authenticate))
        .with_state(state.clone());
    // Everything else: authenticate, then the 256 KiB body buffering, then the route
    // guards. `/mcp` and the plugin call have no route guard: each checks its own scope.
    let authed = Router::new()
        .route("/v1/whoami", get(routes::whoami))
        .merge(reads)
        .merge(writes)
        .route(
            "/v1/plugins/{plugin}/tools/{tool}",
            post(plugin_tools::call),
        )
        .route_service("/mcp", mcp::service(&state))
        .fallback(routes::not_found)
        .method_not_allowed_fallback(routes::method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(from_fn_with_state(MAX_BODY_BYTES, auth::limit_body))
        .layer(from_fn_with_state(state.clone(), auth::authenticate))
        .with_state(state);
    let health = Router::new()
        .route("/v1/health", get(routes::health))
        .method_not_allowed_fallback(routes::method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(from_fn_with_state(MAX_BODY_BYTES, auth::limit_body));
    Router::new()
        .merge(health)
        .merge(authed)
        .merge(collect)
        .merge(voice)
}

/// Runs one write to its end even when the caller hangs up: the work is spawned as
/// its own task and awaited here, so dropping the request's future cannot leave a
/// capture saved without its job (the chat upload closes the same gap with a spawn).
/// A join error — the task died — is a logged 500 that holds no content.
pub(crate) async fn run_to_end<T, F>(endpoint: &'static str, work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ApiError>> + Send + 'static,
{
    match tokio::spawn(work).await {
        Ok(result) => result,
        // The join error's text carries the task's panic message, which can quote the
        // owner's text: the log names the endpoint only, never the payload.
        Err(_) => {
            tracing::warn!(endpoint = %endpoint, "api: write task died");
            Err(ApiError::Internal)
        }
    }
}

/// Serves the API on a bound listener until `shutdown` resolves, then finishes the requests
/// in flight.
pub async fn serve(
    listener: tokio::net::TcpListener,
    state: ApiState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ApiError> {
    let token = state.shutdown.clone();
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async move {
            shutdown.await;
            // Open MCP streams never end by themselves; the graceful wait needs them closed.
            token.cancel();
        })
        .await
        .map_err(|e| ApiError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use crate::{ApiError, run_to_end};

    /// The user's text a panic message may quote; it must never reach a log line.
    const MARKER: &str = "private-owner-text-9f3a";

    /// A task that dies with the marker in its panic message.
    async fn dying_work() -> Result<u32, ApiError> {
        panic!("slice index out of bounds on {}", MARKER);
    }

    /// A buffer that collects what the logging subscriber writes to it.
    #[derive(Clone, Default)]
    struct Buffer(std::sync::Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            // A poisoned lock still holds the bytes written before the panic.
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A task that dies logs no panic text: the warning keeps the endpoint, and the
    /// caller gets the fixed `ApiError::Internal`, which holds no content.
    #[test]
    fn a_task_that_dies_logs_no_panic_text() {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::WARN)
            .finish();
        let outcome = tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("a current-thread runtime");
            runtime.block_on(run_to_end("ep-7c1", dying_work()))
        });
        assert!(
            matches!(outcome, Err(ApiError::Internal)),
            "the caller sees the fixed internal error: {outcome:?}"
        );
        let written = buffer.0.lock().unwrap_or_else(|e| e.into_inner());
        let logs = String::from_utf8_lossy(&written);
        assert!(
            logs.contains("api: write task died"),
            "the task's death is still logged: {logs:?}"
        );
        assert!(logs.contains("ep-7c1"), "the endpoint is kept: {logs:?}");
        assert!(
            !logs.contains(MARKER),
            "the panic text stays out of the log: {logs:?}"
        );
    }
}
