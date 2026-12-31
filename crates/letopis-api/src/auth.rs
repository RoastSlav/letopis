//! Bearer-token authentication, the call log and the body limit.

use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::{ApiCall, ApiClient, Scope, token_hash};
use tracing::warn;

use crate::{ApiError, ApiState};

/// How many results an answer held, reported by a handler through a response extension
/// for the call log. Absent means 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResultCount(pub u32);

/// The endpoint name logged for a path no route matched.
const UNMATCHED: &str = "unmatched";

/// The bearer token in the `Authorization` header, if there is one.
fn bearer_token(request: &Request) -> Option<&str> {
    let value = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty()).then_some(token.trim())
}

/// Rejects a request without a live client's token; otherwise puts the client in the
/// request extensions, runs the handler and logs the call.
pub(crate) async fn authenticate(
    State(state): State<ApiState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(token) = bearer_token(&request) else {
        return ApiError::Unauthorized.into_response();
    };
    let client = match state
        .deps
        .store
        .api_client_by_token(&token_hash(token))
        .await
    {
        Ok(Some(client)) => client,
        Ok(None) => return ApiError::Unauthorized.into_response(),
        Err(e) => {
            warn!("api: client lookup failed: {e}");
            return ApiError::Internal.into_response();
        }
    };
    let endpoint = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(UNMATCHED, MatchedPath::as_str)
        .to_string();
    let client_id = client.id;
    request.extensions_mut().insert(client);

    let response = next.run(request).await;

    let call = ApiCall {
        client: client_id,
        at: state.deps.clock.now(),
        endpoint,
        status: response.status().as_u16(),
        results: response
            .extensions()
            .get::<ResultCount>()
            .map_or(0, |count| count.0),
    };
    if let Err(e) = state.deps.store.record_api_call(&call).await {
        warn!("api: could not log a call to {}: {e}", call.endpoint);
    }
    response
}

/// Route guard (one per route group, inside [`authenticate`] so a refusal is logged): lets the
/// request through only when the calling client holds the scope in the layer's state.
pub(crate) async fn require(State(scope): State<Scope>, request: Request, next: Next) -> Response {
    match request.extensions().get::<ApiClient>() {
        Some(client) if client.has_scope(&scope) => next.run(request).await,
        Some(_) => ApiError::Forbidden(scope).into_response(),
        None => ApiError::Unauthorized.into_response(),
    }
}

/// Whether reading the body stopped because it went over the limit (and not for any other
/// reason, such as the client hanging up).
fn is_length_limit(error: &axum::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = source {
        if e.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        source = e.source();
    }
    false
}

/// Refuses a request whose body is over the limit the layer's state carries (`State<usize>`),
/// whatever the route: the body is read (up to the limit) before anything else sees the
/// request. Each route group applies this with its own limit — 256 KiB for the normal
/// routes, [`crate::COLLECT_MAX_BODY_BYTES`] for `/v1/collect`.
pub(crate) async fn limit_body(
    State(limit): State<usize>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => {
            next.run(Request::from_parts(parts, Body::from(bytes)))
                .await
        }
        Err(e) if is_length_limit(&e) => ApiError::PayloadTooLarge.into_response(),
        Err(_) => ApiError::BadRequest("could not read the request body".into()).into_response(),
    }
}
