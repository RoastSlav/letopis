//! `POST /v1/voice` and `GET /v1/voice/{capture}`: the desktop
//! push-to-talk helper's endpoints. The POST body is the raw audio bytes; the rules
//! (the limits, the trusted rule) are in [`letopis_engine::api_voice`]. The route
//! carries its own body limit ([`crate::VOICE_MAX_BODY_BYTES`]) and the `voice`
//! scope guard.

use axum::Extension;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use letopis_core::api_client::ApiClient;
use letopis_core::ids::CaptureId;
use letopis_engine::api_voice::{self, VoiceError};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::{ApiError, ApiState, ResultCount, run_to_end};

/// The answer text for a duration outside 0–600 seconds (or unparseable).
const DURATION_TEXT: &str = "duration must be 0 to 600 seconds";

/// The query of both voice routes.
#[derive(Debug, Deserialize)]
pub(crate) struct VoiceQuery {
    /// The recording's duration in seconds, when the helper knows it.
    duration: Option<String>,
    /// The highest `seq` the caller has seen; default 0.
    after: Option<String>,
}

/// Turns a rule the engine refused into a 400, and anything else into a logged 500.
fn voice_error(e: VoiceError) -> ApiError {
    match e {
        VoiceError::Invalid(text) => ApiError::BadRequest(text),
        VoiceError::Engine(e) => {
            warn!("api: voice failed: {e}");
            ApiError::Internal
        }
    }
}

/// The `Content-Type` normalized and checked: parameters cut, trimmed, lowercased,
/// the shape a media type may have (as the web upload checks it), and `audio/*`.
/// Anything else is the fixed-text 400; the normalized type is what the engine
/// stores, so the `audio/` check is not case-sensitive.
fn audio_mime(headers: &HeaderMap) -> Result<String, ApiError> {
    let raw = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    let mime = raw.map(|value| {
        let (head, _) = value.split_once(';').unwrap_or((value, ""));
        head.trim().to_ascii_lowercase()
    });
    match mime {
        Some(mime) if shape(&mime) && mime.starts_with("audio/") => Ok(mime),
        _ => Err(ApiError::BadRequest("the body must be audio".into())),
    }
}

/// Whether `mime` is `<type>/<subtype>`, both 1-64 characters, the first of
/// `[a-z0-9]`, the rest of `[a-z0-9.+-]` — the shape the web upload accepts, checked
/// by hand, no word list.
fn shape(mime: &str) -> bool {
    let Some((kind, subtype)) = mime.split_once('/') else {
        return false;
    };
    part(kind) && part(subtype)
}

/// One half of a media type: 1-64 characters, the first of `[a-z0-9]`, the rest of
/// `[a-z0-9.+-]`.
fn part(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
        && text.chars().count() <= 64
}

/// The `duration` query: absent means `None`; a finite float 0–600, else the 400.
fn duration_secs(text: Option<&str>) -> Result<Option<f64>, ApiError> {
    let Some(text) = text else {
        return Ok(None);
    };
    let seconds: f64 = text
        .parse()
        .map_err(|_| ApiError::BadRequest(DURATION_TEXT.into()))?;
    if !seconds.is_finite() || !(0.0..=api_voice::MAX_DURATION_SECS).contains(&seconds) {
        return Err(ApiError::BadRequest(DURATION_TEXT.into()));
    }
    Ok(Some(seconds))
}

/// `POST /v1/voice`: one voice recording, as raw audio bytes, into the user's app
/// chat. Answers `201 {"capture", "after"}`: `after` is the conversation's highest
/// `seq` before the capture was taken, so the helper polls from it and sees
/// everything that follows. The call log carries 1.
///
/// The optional `Idempotency-Key` header (1–200 characters): the same key with
/// the same audio twice answers `201` with the stored `capture` and `after` — one
/// capture, one chat row; other audio is a new recording. A header that is there
/// but not valid text is a 400.
pub(crate) async fn send(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    headers: HeaderMap,
    Query(query): Query<VoiceQuery>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let mime = audio_mime(&headers)?;
    if body.is_empty() {
        return Err(ApiError::BadRequest("the recording is empty".into()));
    }
    let duration = duration_secs(query.duration.as_deref())?;
    let key = match headers.get("idempotency-key") {
        None => None,
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| {
                    ApiError::BadRequest("the Idempotency-Key header is not valid text".into())
                })?
                .to_string(),
        ),
    };
    // Spawned, so a hang-up cannot cut the write in half between saving the capture
    // and queueing its job (the chat upload does the same).
    let deps = state.deps.clone();
    let client_name = client.name.clone();
    let (id, after) = run_to_end("POST /v1/voice", async move {
        api_voice::send_keyed(&deps, &client_name, &body, &mime, duration, key.as_deref())
            .await
            .map_err(voice_error)
    })
    .await?;
    let answer = json!({ "capture": id, "after": after });
    Ok((StatusCode::CREATED, Extension(ResultCount(1)), Json(answer)).into_response())
}

/// `GET /v1/voice/{capture}?after=<seq>`: where the recording stands and the
/// owner's chat's out-rows since `after` (default 0), at most 20. The capture must
/// exist and be an `App` capture — a `voice` client cannot probe other captures.
/// Sensitivity: `transcript` and `messages` are filled only for a trusted
/// client; an untrusted one gets the status, `null` and `[]`.
pub(crate) async fn status(
    State(state): State<ApiState>,
    Extension(client): Extension<ApiClient>,
    Path(capture): Path<String>,
    Query(query): Query<VoiceQuery>,
) -> Result<Response, ApiError> {
    let id: CaptureId = capture
        .parse()
        .map_err(|_| ApiError::BadRequest("the capture id is not a valid id".into()))?;
    let after = match query.after.as_deref() {
        None => 0,
        Some(text) => text
            .parse()
            .map_err(|_| ApiError::BadRequest("after must be a number".into()))?,
    };
    let view = api_voice::status(&state.deps, id, after, client.trusted)
        .await
        .map_err(voice_error)?
        .ok_or(ApiError::NotFound)?;
    let messages: Vec<Value> = view
        .messages
        .iter()
        .map(|message| json!({ "seq": message.seq, "text": message.text }))
        .collect();
    let count = u32::try_from(messages.len()).unwrap_or(u32::MAX);
    let answer = json!({
        "status": view.status,
        "transcript": view.transcript,
        "messages": messages,
        "seq": view.seq,
    });
    Ok((Extension(ResultCount(count)), Json(answer)).into_response())
}
