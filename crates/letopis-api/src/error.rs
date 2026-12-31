//! The one error type: every failure is JSON `{"error": "<text>"}`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::Scope;

/// What can go wrong answering an API request, or running the server.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// No token, an unknown token or a revoked client: all three look the same.
    #[error("unauthorized")]
    Unauthorized,
    /// The client lacks the scope the route needs.
    #[error("forbidden: needs scope {0}")]
    Forbidden(Scope),
    /// No such route.
    #[error("not found")]
    NotFound,
    /// The request is malformed; the text says what is wrong with it.
    #[error("{0}")]
    BadRequest(String),
    /// The route exists but not for this HTTP method.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// The request body is over the limit.
    #[error("request body too large")]
    PayloadTooLarge,
    /// Forbidden for a reason other than a missing scope; the text says why.
    #[error("{0}")]
    Refused(String),
    /// What the request needs is not running (a plugin); the text says what.
    #[error("{0}")]
    ServiceUnavailable(String),
    /// A plugin tool failed; the text is its message.
    #[error("{0}")]
    BadGateway(String),
    /// A plugin tool did not answer in time.
    #[error("{0}")]
    GatewayTimeout(String),
    /// Something failed on our side; the cause is logged, not sent.
    #[error("internal error")]
    Internal,
    /// The server's socket failed.
    #[error("server i/o: {0}")]
    Io(String),
}

impl ApiError {
    /// The HTTP status this error answers with.
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            ApiError::Unauthorized => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden(_) | ApiError::Refused(_) => StatusCode::FORBIDDEN,
            ApiError::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::BadGateway(_) => StatusCode::BAD_GATEWAY,
            ApiError::GatewayTimeout(_) => StatusCode::GATEWAY_TIMEOUT,
            ApiError::NotFound => StatusCode::NOT_FOUND,
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            ApiError::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ApiError::Internal | ApiError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let text = match self {
            ApiError::Io(_) => "internal error".to_string(),
            other => other.to_string(),
        };
        (status, Json(serde_json::json!({ "error": text }))).into_response()
    }
}
