//! `POST /v1/turns`: an assistant app's conversation turns, stored per session.
//! Parsing and JSON only; the rules are in [`letopis_engine::api_writes::turns`].

use axum::Extension;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use letopis_core::api_client::ApiClient;
use letopis_core::turn::Speaker;
use letopis_engine::api_session::{end_session, schedule_filing, session_channel};
use letopis_engine::api_writes::turns::{ApiTurn, store_turns};
use serde::Deserialize;
use serde_json::json;

use crate::captures::write_error;
use crate::reads::parse_body;
use crate::{ApiError, ApiState, ResultCount, run_to_end};

/// One turn of the request.
#[derive(Debug, Deserialize)]
struct TurnBody {
    key: String,
    role: String,
    text: String,
    at: Option<Timestamp>,
}

/// The body of `POST /v1/turns`.
#[derive(Debug, Deserialize)]
struct TurnsBody {
    session: String,
    turns: Vec<TurnBody>,
}

/// `POST /v1/turns`: stores the turns under the session's conversation channel, once per key.
pub(crate) async fn create(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: TurnsBody = parse_body(&body)?;
    let mut turns = Vec::with_capacity(body.turns.len());
    for turn in body.turns {
        let speaker = match turn.role.as_str() {
            "owner" => Speaker::User,
            "assistant" => Speaker::Assistant,
            other => {
                return Err(ApiError::BadRequest(format!(
                    "role must be owner or assistant, not {other:?}"
                )));
            }
        };
        turns.push(ApiTurn {
            key: turn.key,
            speaker,
            text: turn.text,
            at: turn.at,
        });
    }
    let outcome = {
        // The turns and the filing's queueing run in their own task, so a hang-up
        // cannot leave the user's turns saved without a filing ever queued.
        let deps = state.deps.clone();
        let client_name = client.name.clone();
        let session = body.session.clone();
        let idle = SignedDuration::from_mins(i64::from(state.session_idle_minutes));
        run_to_end("/v1/turns", async move {
            let outcome = store_turns(&deps, &client_name, &session, turns)
                .await
                .map_err(write_error)?;
            if outcome.owner_turns > 0 {
                // A failure to queue the filing is logged, and the next owner turn
                // queues it again.
                let channel = session_channel(&client_name, &session);
                if let Err(e) = schedule_filing(&deps, &channel, idle).await {
                    tracing::error!(error = %e, "could not queue the session filing");
                }
            }
            Ok(outcome)
        })
        .await?
    };
    let stored = u32::try_from(outcome.stored).unwrap_or(u32::MAX);
    let answer = json!({
        "stored": outcome.stored,
        "duplicates": outcome.duplicates,
        "skipped": outcome.skipped,
    });
    Ok((Extension(ResultCount(stored)), Json(answer)).into_response())
}

/// The body of `POST /v1/sessions/end`.
#[derive(Debug, Deserialize)]
struct EndBody {
    session: String,
}

/// `POST /v1/sessions/end`: the app says the session ended, so its unfiled owner messages are
/// filed now. `202 {"queued": bool}`; `false` when a filing at the end was already queued.
pub(crate) async fn end(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let body: EndBody = parse_body(&body)?;
    let queued = end_session(&state.deps, &client.name, &body.session)
        .await
        .map_err(write_error)?;
    Ok((
        StatusCode::ACCEPTED,
        Extension(ResultCount(u32::from(queued))),
        Json(json!({ "queued": queued })),
    )
        .into_response())
}
