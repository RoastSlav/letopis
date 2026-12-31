//! What the chat routes answer in JSON: one row as JSON
//! ([`message_json`]), the poll's wait clamp, the fixed error texts and the one
//! conversation the routes use. Nothing here is logged and nothing here builds HTML:
//! the page's script renders the rows with `textContent`.

use std::time::Duration;

use axum::http::HeaderMap;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use letopis_core::chat::ChannelRef;
use letopis_core::ports::AppMessage;

/// The longest wait a poll may hold a request, in seconds.
pub const MAX_WAIT_SECS: u64 = 25;

/// The rows the first poll returns: the newest ones, in conversation order.
pub const FIRST_POLL_ROWS: u32 = 50;

/// The rows a poll that follows an `after` returns.
pub const AFTER_POLL_ROWS: u32 = 200;

/// The rows a `?before=` answer carries: the same page as the first poll.
pub const BEFORE_ROWS: u32 = 50;

/// How long the poll sleeps between two store reads while it waits for a row.
pub const POLL_STEP: Duration = Duration::from_millis(500);

/// The header the JSON routes carry the CSRF token in: the page's script
/// reads it from the page's `data-csrf` attribute, never from a URL.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// What every `/chat*` route answers when the state carries no chat helper: the
/// app chat is not wired (page says the same in words).
pub const NOT_RUNNING: &str = "the app chat is not running";

/// What a body that is not the JSON the route asked for answers.
pub const BAD_BODY: &str = "that is not a valid request";

/// What a `key` that is not a UUID answers: the send and the upload
/// refuse it before anything is stored.
pub const BAD_KEY: &str = "that key is not valid";

/// What a file the file store does not hold, or holds under another shape, answers.
pub const NO_FILE: &str = "no such file";

/// What a request whose CSRF token is missing or wrong answers: the JSON of the
/// words the stale form's page carries (every chat error is
/// JSON, never the error layer's page).
pub const STALE_FORM: &str = "this page is out of date, reload it";

/// A JSON answer: `{"error":"<fixed text>"}`. The text is one of the constants
/// above or a route's own fixed sentence — never a request value, an id or a path.
pub fn error(status: StatusCode, text: &str) -> Response {
    (status, axum::Json(serde_json::json!({ "error": text }))).into_response()
}

/// The poll's answer: `200` with the rows and the `seq` to poll from.
pub fn answer(rows: Vec<AppMessage>, seq: i64) -> Response {
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "messages": rows.iter().map(message_json).collect::<Vec<_>>(),
            "seq": seq,
        })),
    )
        .into_response()
}

/// The first poll's answer: the rows, the `seq` to poll from, and
/// `more` — whether the channel holds older rows behind them, for the page's
/// "Show older messages" button.
pub fn first_answer(rows: Vec<AppMessage>, seq: i64, more: bool) -> Response {
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "messages": rows.iter().map(message_json).collect::<Vec<_>>(),
            "seq": seq,
            "more": more,
        })),
    )
        .into_response()
}

/// The `?before=` answer: the older rows and `more` — whether older
/// rows are still behind them. No `seq`: the poll's cursor never moves on a
/// before answer.
pub fn older_answer(rows: Vec<AppMessage>, more: bool) -> Response {
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({
            "messages": rows.iter().map(message_json).collect::<Vec<_>>(),
            "more": more,
        })),
    )
        .into_response()
}

/// The `201` of a row the route stored: `{"message": <row JSON>}`.
pub fn created(row: serde_json::Value) -> Response {
    (
        StatusCode::CREATED,
        axum::Json(serde_json::json!({ "message": row })),
    )
        .into_response()
}

/// The `202` of a press: `{}` — what the press did arrives through the poll.
pub fn accepted() -> Response {
    (StatusCode::ACCEPTED, axum::Json(serde_json::json!({}))).into_response()
}

/// The 503 of [`NOT_RUNNING`]: the state has no chat helper.
pub fn not_running() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, NOT_RUNNING)
}

/// The 400 of [`BAD_BODY`]: a body or a query the route cannot read.
pub fn bad_body() -> Response {
    error(StatusCode::BAD_REQUEST, BAD_BODY)
}

/// The 403 of [`STALE_FORM`]: a POST whose CSRF token is missing or wrong.
pub fn stale() -> Response {
    error(StatusCode::FORBIDDEN, STALE_FORM)
}

/// The 404 of [`NO_FILE`].
pub fn no_file() -> Response {
    error(StatusCode::NOT_FOUND, NO_FILE)
}

/// The one conversation the chat page reads and writes: `app:owner` (a call: the
/// channel never comes from the request).
#[must_use]
pub fn channel() -> ChannelRef {
    ChannelRef::owner("app")
}

/// The CSRF token of a JSON request: the `X-CSRF-Token` header's value, empty when
/// the header is missing or not ASCII (the check refuses an empty token).
#[must_use]
pub fn csrf_header(headers: &HeaderMap) -> &str {
    headers
        .get(CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

/// How long a poll's `wait` holds the request: the raw text as whole seconds, 0 when
/// it is missing or not a number, never over [`MAX_WAIT_SECS`].
#[must_use]
pub fn clamp_wait(raw: &str) -> Duration {
    Duration::from_secs(raw.trim().parse::<u64>().unwrap_or(0).min(MAX_WAIT_SECS))
}

/// One stored row as the JSON the page renders: the id and the `seq`, the direction,
/// the text, the typed lines, the buttons (by their encoded id), the images (only
/// the shas that are one), the reactions, the row it answers and its time as RFC 3339.
/// The text is raw: the JSON escapes it, the page sets it with `textContent`.
#[must_use]
pub fn message_json(row: &AppMessage) -> serde_json::Value {
    serde_json::json!({
        "id": row.id,
        "seq": row.seq,
        "direction": row.direction.as_str(),
        "text": row.text,
        "lines": row.lines.iter().map(|line| serde_json::json!({
            "kind": line.kind.tag(),
            "text": line.text,
        })).collect::<Vec<_>>(),
        "buttons": row.buttons.iter().map(|button| serde_json::json!({
            "label": button.label,
            "id": button.action.encode(),
        })).collect::<Vec<_>>(),
        "images": row.images.iter().filter(|sha| is_sha(sha)).cloned().collect::<Vec<_>>(),
        "reactions": row.reactions,
        "reply_to": row.reply_to,
        "at": row.at.to_string(),
    })
}

/// Whether `sha` is a SHA-256 as 64 lowercase hex characters — the only shape a
/// `/chat/file/<sha>` URL is built from (never free text).
#[must_use]
pub fn is_sha(sha: &str) -> bool {
    sha.len() == 64
        && sha
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
}

/// The bytes' image type from the signature the file starts with: PNG, JPEG, GIF or
/// WebP, and nothing else (the store also holds audio and documents, and this route
/// never serves them). `None` for anything else.
#[must_use]
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    const JPEG: &[u8] = &[0xff, 0xd8, 0xff];
    const GIF: &[u8] = b"GIF8";
    if bytes.starts_with(PNG) {
        Some("image/png")
    } else if bytes.starts_with(JPEG) {
        Some("image/jpeg")
    } else if bytes.starts_with(GIF) {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The image itself: `200` with its type from the signature, a private cache the
/// browser may keep the picture under, and `nosniff` (the security layer sets it on
/// every response too; the route sets it itself, so the answer is right alone).
pub fn image_response(mime: &'static str, bytes: Vec<u8>) -> Response {
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, max-age=3600"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response
}
