//! The HTTP API inside `letopis serve`: binding the configured address and running
//! [`letopis_api`] next to the worker.

use std::future::Future;

use letopis_api::ApiState;
use letopis_config::Api;
use letopis_engine::deps::Deps;
use tokio::net::TcpListener;

use crate::error::HubError;

/// Binds the configured API address, or `None` when there is no `[api]` section. A
/// bind failure is a start-up error naming the address, never a silently missing API.
///
/// # Errors
///
/// [`HubError::Api`] when the address cannot be bound.
pub async fn bind(api: Option<&Api>) -> Result<Option<TcpListener>, HubError> {
    let Some(api) = api else {
        return Ok(None);
    };
    let listener = TcpListener::bind(api.listen)
        .await
        .map_err(|e| HubError::Api(format!("cannot listen on {}: {e}", api.listen)))?;
    tracing::info!(listen = %api.listen, "api: listening");
    Ok(Some(listener))
}

/// Serves the API on `listener` until `shutdown` resolves. With no listener (no `[api]`
/// section) it never finishes, so the caller's `select!` is not cut short.
///
/// # Errors
///
/// [`HubError::Api`] when the server's socket fails.
pub async fn run(
    listener: Option<TcpListener>,
    deps: Deps,
    recall_floor: f32,
    session_idle_minutes: u32,
    allowed_hosts: Option<Vec<String>>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), HubError> {
    let state = ApiState::new(deps)
        .with_recall_floor(recall_floor)
        .with_session_idle_minutes(session_idle_minutes)
        .with_allowed_hosts(allowed_hosts);
    serve(listener, state, shutdown).await
}

/// [`run`] over a state the caller built (the hub adds the plugin tools to it).
///
/// # Errors
///
/// [`HubError::Api`] when the server's socket fails.
pub async fn serve(
    listener: Option<TcpListener>,
    state: ApiState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), HubError> {
    let Some(listener) = listener else {
        return std::future::pending().await;
    };
    letopis_api::serve(listener, state, shutdown)
        .await
        .map_err(|e| HubError::Api(e.to_string()))
}
