//! The write endpoints: captures and memory notes from assistant apps, and reading a
//! capture back. Parsing and JSON only; the rules are in [`letopis_engine::api_writes`].

use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_core::capture::CaptureSource;
use letopis_core::ids::CaptureId;
use letopis_engine::api_reads;
use letopis_engine::api_writes::{
    self, ApiWrite, WriteError, WriteOutcome, check_key, check_session, check_text,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::reads::parse_body;
use crate::{ApiError, ApiState, ResultCount, run_to_end};

/// The bounds of a memory write's `target`, in characters.
const TARGET_RANGE: (usize, usize) = (1, 40);

/// Turns a rule the engine refused into a 400, and anything else into a logged 500.
pub(crate) fn write_error(e: WriteError) -> ApiError {
    match e {
        WriteError::Invalid(text) => ApiError::BadRequest(text),
        WriteError::Engine(e) => {
            warn!("api: write failed: {e}");
            ApiError::Internal
        }
    }
}

/// Saves one write and answers `201` (saved) or `200` (the key was used before). The
/// write runs in its own task, so a hang-up cannot cut it in half between saving the
/// capture and queueing its job.
async fn save(
    state: &ApiState,
    write: ApiWrite,
    endpoint: &'static str,
) -> Result<Response, ApiError> {
    let deps = state.deps.clone();
    let outcome = run_to_end(endpoint, async move {
        api_writes::write_capture(&deps, write)
            .await
            .map_err(write_error)
    })
    .await?;
    let (status, id, count, duplicate) = match outcome {
        WriteOutcome::Saved(id) => (StatusCode::CREATED, id, 1, false),
        WriteOutcome::Duplicate(id) => (StatusCode::OK, id, 0, true),
    };
    let current = match state.deps.store.capture(id).await {
        Ok(Some(capture)) => capture.status,
        Ok(None) => letopis_core::capture::CaptureStatus::Pending,
        Err(e) => {
            warn!("api: could not read a saved capture: {e}");
            return Err(ApiError::Internal);
        }
    };
    let body = json!({ "capture": id, "status": current, "duplicate": duplicate });
    Ok((status, Extension(ResultCount(count)), Json(body)).into_response())
}

/// The body of `POST /v1/captures`.
#[derive(Debug, Deserialize)]
struct CaptureBody {
    text: String,
    key: String,
    session: Option<String>,
}

/// `POST /v1/captures`: the user's own words, sent by an assistant app, into the normal
/// capture pipeline.
pub(crate) async fn create(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: CaptureBody = parse_body(&body)?;
    save(
        &state,
        ApiWrite {
            client: client.name,
            text: body.text,
            key: body.key,
            session: body.session,
            source: CaptureSource::Api,
        },
        "/v1/captures",
    )
    .await
}

/// The body of `POST /v1/memory-writes`. `previous_content` is accepted and not used.
#[derive(Debug, Deserialize)]
struct MemoryBody {
    action: String,
    target: String,
    content: Option<String>,
    key: Option<String>,
    session: Option<String>,
}

/// `POST /v1/memory-writes`: a mirror of an assistant app's own memory writes. `add` and
/// `replace` save the content as an `ApiNote` capture (filed `Inferred`); `remove` is
/// ignored, because an assistant's housekeeping never deletes the user's knowledge.
pub(crate) async fn memory_write(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: MemoryBody = parse_body(&body)?;
    let targets = body.target.chars().count();
    if targets < TARGET_RANGE.0 || targets > TARGET_RANGE.1 {
        return Err(ApiError::BadRequest(format!(
            "target must be {} to {} characters",
            TARGET_RANGE.0, TARGET_RANGE.1
        )));
    }
    match body.action.as_str() {
        "remove" => Ok((
            Extension(ResultCount(0)),
            Json(json!({ "status": "ignored" })),
        )
            .into_response()),
        "add" | "replace" => {
            let content = body
                .content
                .ok_or_else(|| ApiError::BadRequest("content is required".into()))?;
            let key = body
                .key
                .ok_or_else(|| ApiError::BadRequest("key is required".into()))?;
            check_text("content", &content).map_err(write_error)?;
            check_key(&key).map_err(write_error)?;
            if let Some(session) = &body.session {
                check_session(session).map_err(write_error)?;
            }
            save(
                &state,
                ApiWrite {
                    client: client.name,
                    text: content,
                    key,
                    session: body.session,
                    source: CaptureSource::ApiNote,
                },
                "/v1/memory-writes",
            )
            .await
        }
        other => Err(ApiError::BadRequest(format!(
            "action must be add, replace or remove, not {other:?}"
        ))),
    }
}

/// `GET /v1/captures/{id}`: where an API capture stands and the items it filed. Captures
/// from other sources are the same 404 as unknown ids.
pub(crate) async fn one(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: CaptureId = id
        .parse()
        .map_err(|_| ApiError::BadRequest("the capture id is not a valid id".into()))?;
    let view = api_reads::capture(&state.deps, id, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: capture read failed: {e}");
            ApiError::Internal
        })?
        .ok_or(ApiError::NotFound)?;
    let items: Vec<Value> = view
        .items
        .iter()
        .map(|(id, line)| json!({ "id": id, "line": line }))
        .collect();
    let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let answer = json!({
        "id": id,
        "status": view.status,
        "error": view.error,
        "items": items,
    });
    Ok((Extension(ResultCount(count)), Json(answer)).into_response())
}
