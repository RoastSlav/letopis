//! The read endpoints: recall, search and one item. Parsing and JSON only; the logic is
//! in [`letopis_engine::api_reads`].

use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_core::ids::ItemId;
use letopis_engine::api_reads::{self, HistoryRequest, RecallRequest};
use letopis_engine::error::EngineError;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::{ApiError, ApiState, ResultCount};

/// A JSON request body, with a plain JSON 400 when it does not parse.
pub(crate) fn parse_body<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(bytes)
        .map_err(|e| ApiError::BadRequest(format!("bad request body: {e}")))
}

/// The default and the bounds of `GET /v1/search`'s `limit`.
const SEARCH_LIMIT_DEFAULT: u32 = 8;
const SEARCH_LIMIT_RANGE: (u32, u32) = (1, 20);
/// The bounds of `GET /v1/search`'s `q`, in characters.
const QUERY_RANGE: (usize, usize) = (1, 500);

/// The body of `POST /v1/recall`.
#[derive(Debug, Deserialize)]
struct RecallBody {
    query: String,
    #[serde(default)]
    exclude: Vec<ItemId>,
    limit: Option<u32>,
    max_chars: Option<usize>,
}

/// `POST /v1/recall`: the fenced context block for one message, and which items are in it.
pub(crate) async fn recall(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: RecallBody = parse_body(&body)?;
    let request = RecallRequest {
        query: body.query,
        exclude: body.exclude,
        limit: body.limit,
        max_chars: body.max_chars,
    };
    let block = api_reads::recall(&state.deps, request, state.recall_floor, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: recall failed: {e}");
            ApiError::Internal
        })?;
    let count = u32::try_from(block.items.len()).unwrap_or(u32::MAX);
    let items: Vec<Value> = block
        .items
        .iter()
        .map(|item| json!({ "id": item.id, "similarity": item.similarity }))
        .collect();
    let mut answer = json!({ "context": block.context, "items": items });
    if let Some(note) = block.note {
        answer["note"] = json!(note);
    }
    Ok((Extension(ResultCount(count)), Json(answer)).into_response())
}

/// The query string of `GET /v1/search`.
#[derive(Debug, Deserialize)]
pub(crate) struct SearchParams {
    q: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    include_closed: bool,
}

/// `GET /v1/search?q=&limit=&include_closed=`: items found by words and by meaning.
pub(crate) async fn search(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    params: Result<Query<SearchParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = params.map_err(|e| ApiError::BadRequest(e.body_text()))?;
    let q = params.q.unwrap_or_default();
    let chars = q.trim().chars().count();
    if chars < QUERY_RANGE.0 || chars > QUERY_RANGE.1 {
        return Err(ApiError::BadRequest(format!(
            "q must be {} to {} characters",
            QUERY_RANGE.0, QUERY_RANGE.1
        )));
    }
    let limit = params
        .limit
        .unwrap_or(SEARCH_LIMIT_DEFAULT)
        .clamp(SEARCH_LIMIT_RANGE.0, SEARCH_LIMIT_RANGE.1);
    let found = api_reads::search(
        &state.deps,
        q.trim(),
        limit,
        params.include_closed,
        client.trusted,
    )
    .await
    .map_err(|e| {
        warn!("api: search failed: {e}");
        ApiError::Internal
    })?;
    let count = u32::try_from(found.len()).unwrap_or(u32::MAX);
    let items: Vec<Value> = found
        .iter()
        .map(|(item, line)| {
            json!({
                "id": item.id,
                "kind": item.kind,
                "title": item.title,
                "status": item.status,
                "line": line,
            })
        })
        .collect();
    Ok((
        Extension(ResultCount(count)),
        Json(json!({ "items": items })),
    )
        .into_response())
}

/// The query string of `GET /v1/history`.
#[derive(Debug, Deserialize)]
pub(crate) struct HistoryParams {
    q: Option<String>,
    kind: Option<String>,
    since: Option<String>,
    until: Option<String>,
    limit: Option<u32>,
}

/// `GET /v1/history?q=&kind=&since=&until=&limit=`: the saved passive history —
/// browser visits, files, AI-chat exports. The records are `Sensitive`:
/// only a trusted client gets them; an untrusted one gets an empty list, never a
/// 403, so it cannot probe what exists.
pub(crate) async fn history(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    params: Result<Query<HistoryParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = params.map_err(|e| ApiError::BadRequest(e.body_text()))?;
    let request = HistoryRequest {
        query: params.q.unwrap_or_default(),
        kind: params.kind,
        since: params.since,
        until: params.until,
        limit: params.limit,
    };
    let records = api_reads::history(&state.deps, client.trusted, request)
        .await
        .map_err(history_error)?;
    let count = u32::try_from(records.len()).unwrap_or(u32::MAX);
    let items: Vec<Value> = records
        .iter()
        .map(|record| {
            json!({
                "kind": record.kind,
                "at": record.at,
                "title": record.title,
                "location": record.location,
                "text": record.text,
            })
        })
        .collect();
    Ok((
        Extension(ResultCount(count)),
        Json(json!({ "records": items })),
    )
        .into_response())
}

/// A rule the engine refused is a 400 naming it; anything else is a logged 500.
fn history_error(e: EngineError) -> ApiError {
    match e {
        EngineError::Invalid(text) => ApiError::BadRequest(text),
        other => {
            warn!("api: history read failed: {other}");
            ApiError::Internal
        }
    }
}

/// `GET /v1/items/{id}`: one item in full. Unknown, removed and (for an untrusted
/// client) `Sensitive` items are all the same 404.
pub(crate) async fn item(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: ItemId = id
        .parse()
        .map_err(|_| ApiError::BadRequest("the item id is not a valid id".into()))?;
    let detail = api_reads::item(&state.deps, id, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: item read failed: {e}");
            ApiError::Internal
        })?
        .ok_or(ApiError::NotFound)?;
    let item = &detail.item;
    let project = detail
        .project
        .as_ref()
        .map(|(id, title)| json!({ "id": id, "title": title }));
    let answer = json!({
        "id": item.id,
        "kind": item.kind,
        "title": item.title,
        "body": item.body,
        "status": item.status,
        "url": item.url,
        "price": item.price,
        "due": item.due,
        "due_time": item.due_time,
        "waiting_on": item.waiting_on,
        "project": project,
        "topics": item.topics,
        "provenance": item.provenance,
        "created_at": item.created_at,
        "updated_at": item.updated_at,
        "line": detail.line,
    });
    Ok((Extension(ResultCount(1)), Json(answer)).into_response())
}
