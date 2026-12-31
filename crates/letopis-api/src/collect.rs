//! `POST /v1/collect`: the desktop collector's batch endpoint. Parsing and JSON
//! only; the rules are in [`letopis_engine::api_collect`]. The route carries its own body
//! limit (2 MiB, see [`crate::COLLECT_MAX_BODY_BYTES`]) and the `collect` scope guard.

use axum::Extension;
use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_engine::api_collect::{self, CollectError, WireRecord};
use letopis_engine::api_collect_settings;
use serde::Deserialize;
use serde_json::json;
use tracing::warn;

use crate::{ApiError, ApiState, ResultCount};

/// The body of `POST /v1/collect`.
#[derive(Debug, Deserialize)]
struct CollectBody {
    records: Vec<WireRecord>,
}

/// Parses the collect body. A malformed body is a fixed-text 400: serde's error text
/// can repeat part of what the client sent, and a batch may carry client content, so
/// the answer names the shape and no value.
fn parse_body(bytes: &[u8]) -> Result<CollectBody, ApiError> {
    serde_json::from_slice(bytes)
        .map_err(|_| ApiError::BadRequest("body must be {\"records\": [...]}".into()))
}

/// Turns a rule the engine refused into a 400, and anything else into a logged 500.
fn collect_error(e: CollectError) -> ApiError {
    match e {
        CollectError::Invalid(text) => ApiError::BadRequest(text),
        CollectError::Engine(e) => {
            warn!("api: collect failed: {e}");
            ApiError::Internal
        }
    }
}

/// `POST /v1/collect`: stores one batch (1–500) of the collector's passive records for
/// the calling client, keyed by (client, kind, key). Answers `200` always with the
/// batch's counts; the call log carries the batch size. No intake, no job, no model
/// call — passive data is never filed.
pub(crate) async fn create(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: CollectBody = parse_body(&body)?;
    let counts = api_collect::collect(&state.deps, &client.name, &body.records)
        .await
        .map_err(collect_error)?;
    let count = u32::try_from(body.records.len()).unwrap_or(u32::MAX);
    let answer = json!({
        "inserted": counts.inserted,
        "updated": counts.updated,
        "unchanged": counts.unchanged,
    });
    Ok((Extension(ResultCount(count)), Json(answer)).into_response())
}

/// `GET /v1/collect/settings`: the stored settings of the calling client's own
/// section — `{"firefox"?: {...}, "folders"?: {...}}`, at least one member. `404` when the
/// client has no section or both members are missing: the collector reads that as "use my
/// file". The call log carries the number of members returned.
pub(crate) async fn settings(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
) -> Result<Response, ApiError> {
    match api_collect_settings::settings_for(&state.deps, &client.name).await {
        Ok(Some(value)) => {
            let count = u32::try_from(value.as_object().map_or(0, serde_json::Map::len))
                .unwrap_or(u32::MAX);
            Ok((Extension(ResultCount(count)), Json(value)).into_response())
        }
        Ok(None) => Err(ApiError::NotFound),
        Err(e) => Err(collect_error(e)),
    }
}
