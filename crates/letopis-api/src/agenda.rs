//! `GET /v1/upcoming` and `GET /v1/profile`. Parsing and JSON only.

use axum::Extension;
use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_engine::api_reads::{self, AgendaEntry};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::{ApiError, ApiState, ResultCount};

/// The query string of `GET /v1/upcoming`.
#[derive(Debug, Deserialize)]
pub(crate) struct UpcomingParams {
    days: Option<u32>,
}

/// `GET /v1/upcoming?days=`: dated items from today on, and overdue tasks.
pub(crate) async fn upcoming(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    params: Result<Query<UpcomingParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = params.map_err(|e| ApiError::BadRequest(e.body_text()))?;
    let agenda = api_reads::upcoming(&state.deps, params.days, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: upcoming failed: {e}");
            ApiError::Internal
        })?;
    let count = u32::try_from(agenda.upcoming.len() + agenda.overdue.len()).unwrap_or(u32::MAX);
    let answer = json!({
        "today": agenda.today,
        "upcoming": agenda.upcoming.iter().map(entry).collect::<Vec<Value>>(),
        "overdue": agenda.overdue.iter().map(entry).collect::<Vec<Value>>(),
    });
    Ok((Extension(ResultCount(count)), Json(answer)).into_response())
}

fn entry(entry: &AgendaEntry) -> Value {
    json!({
        "date": entry.date,
        "item": { "id": entry.item.id, "line": entry.line },
    })
}

/// `GET /v1/profile`: the user's standing profile, for a caller's system prompt.
pub(crate) async fn profile(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
) -> Result<Response, ApiError> {
    let profile = api_reads::profile(&state.deps, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: profile failed: {e}");
            ApiError::Internal
        })?;
    let count = u32::try_from(profile.lines).unwrap_or(u32::MAX);
    Ok((
        Extension(ResultCount(count)),
        Json(json!({ "version": profile.version, "text": profile.text })),
    )
        .into_response())
}
