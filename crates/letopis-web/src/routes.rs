//! The basic routes: the health probe and the not-found answer. `/healthz`
//! stays public for good; the not-found answer sits inside `protected`
//! so only a session ever reaches it, and the error layer
//! turns its plain text into the 404 page.

use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderName;
use axum::http::HeaderValue;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::state::WebState;

/// The header the health probe carries: the process's start
/// mark, made once per process, so the restart wait can tell a new process from
/// the one that rendered the page. Nothing about time, version or load.
const START_HEADER: HeaderName = HeaderName::from_static("x-letopis-start");

/// `GET /healthz`: the liveness probe — `ok` in plain text, plus the start mark
/// in [`START_HEADER`] when the process made one. No cookie, no database call:
/// it answers even when the store is down.
pub async fn health(State(state): State<WebState>) -> Response {
    let mut response = (StatusCode::OK, "ok").into_response();
    if let Some(mark) = state.start_mark()
        && let Ok(value) = HeaderValue::from_str(mark)
    {
        response.headers_mut().insert(START_HEADER, value);
    }
    response
}

/// The 404 for every path with no route: plain text, and the error layer turns
/// it into the page with the session's menu. The path goes to the debug log only
/// (never bodies, cookies or headers).
pub async fn not_found(request: Request) -> Response {
    tracing::debug!(path = %request.uri().path(), "web: no route for the path");
    (StatusCode::NOT_FOUND, "Not found").into_response()
}
