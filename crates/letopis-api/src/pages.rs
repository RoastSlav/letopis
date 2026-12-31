//! The standing-page endpoints: the list, one page by id and the me page. Parsing and
//! JSON only; the logic is in [`letopis_engine::api_reads`].

use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_core::ids::PageId;
use letopis_engine::api_reads::{self, PageDetail};
use serde_json::{Value, json};
use tracing::warn;

use crate::{ApiError, ApiState, ResultCount};

/// `GET /v1/pages`: the live pages, newest update first.
pub(crate) async fn list(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
) -> Result<Response, ApiError> {
    let pages = api_reads::page_list(&state.deps, client.trusted)
        .await
        .map_err(|e| {
            warn!("api: page list failed: {e}");
            ApiError::Internal
        })?;
    let count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let pages: Vec<Value> = pages
        .iter()
        .map(|page| {
            json!({
                "id": page.id,
                "question": page.question,
                "scope": page.scope,
                "refreshed_at": page.refreshed_at,
                "blocks": page.blocks,
            })
        })
        .collect();
    Ok((
        Extension(ResultCount(count)),
        Json(json!({ "pages": pages })),
    )
        .into_response())
}

/// `GET /v1/pages/{id}`: one page. Missing, archived and (for an untrusted client)
/// `Sensitive` pages are all the same 404.
pub(crate) async fn one(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id: PageId = id
        .parse()
        .map_err(|_| ApiError::BadRequest("the page id is not a valid id".into()))?;
    answer(&state, Some(id), client.trusted).await
}

/// `GET /v1/pages/me`: the user's own page.
pub(crate) async fn me(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
) -> Result<Response, ApiError> {
    answer(&state, None, client.trusted).await
}

async fn answer(state: &ApiState, id: Option<PageId>, trusted: bool) -> Result<Response, ApiError> {
    let page = api_reads::page(&state.deps, id, trusted)
        .await
        .map_err(|e| {
            warn!("api: page read failed: {e}");
            ApiError::Internal
        })?
        .ok_or(ApiError::NotFound)?;
    let count = u32::try_from(page.block_count()).unwrap_or(u32::MAX);
    Ok((Extension(ResultCount(count)), Json(page_json(&page))).into_response())
}

fn page_json(page: &PageDetail) -> Value {
    let sections: Vec<Value> = page
        .sections
        .iter()
        .map(|section| {
            let blocks: Vec<Value> = section
                .blocks
                .iter()
                .map(|b| json!({ "text": b.text, "inferred": b.inferred }))
                .collect();
            json!({ "name": section.name, "blocks": blocks })
        })
        .collect();
    json!({
        "id": page.id,
        "question": page.question,
        "scope": page.scope,
        "version": page.version,
        "refreshed_at": page.refreshed_at,
        "sections": sections,
        "text": page.text,
    })
}
