//! The basic endpoints: health, whoami and the 404.

use axum::Json;
use axum::extract::Extension;
use letopis_core::api_client::ApiClient;
use serde_json::{Value, json};

use crate::ApiError;

/// `GET /v1/health`: the server is up. Needs no token.
pub(crate) async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

/// `GET /v1/whoami`: the calling client's name, trust and scopes.
pub(crate) async fn whoami(Extension(client): Extension<ApiClient>) -> Json<Value> {
    Json(json!({
        "name": client.name,
        "trusted": client.trusted,
        "scopes": client.scopes.iter().map(ToString::to_string).collect::<Vec<_>>(),
    }))
}

/// A known route called with the wrong HTTP method.
pub(crate) async fn method_not_allowed() -> ApiError {
    ApiError::MethodNotAllowed
}

/// Any route that does not exist.
pub(crate) async fn not_found() -> ApiError {
    ApiError::NotFound
}
