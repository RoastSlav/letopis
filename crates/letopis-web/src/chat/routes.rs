//! The chat's JSON routes: the read the page polls
//! ([`messages`](crate::chat::routes)), the send and the press. The upload and the
//! file route live in [`upload`](crate::chat::upload). Every route answers JSON and
//! nothing is logged but the route, the status and a byte count.

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Extension;
use axum::extract::Json;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::extract::rejection::QueryRejection;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};

use letopis_core::chat::ChannelRef;
use letopis_core::error::StoreError;
use letopis_core::ports::{AppMessage, valid_message_key};
use letopis_engine::api_writes::MAX_TEXT_CHARS;
use letopis_engine::deps::Store;
use serde::Deserialize;

use crate::chat::inbound::AppSendError;
use crate::chat::json;
use crate::csrf;
use crate::session_mw::Current;
use crate::state::WebState;

/// `?after=`, `?wait=` and `?before=` of the read route, as text: a value that
/// does not parse reads as the default, like every other page's query
/// (`limit`).
#[derive(Deserialize)]
struct PollQuery {
    /// The highest `seq` the client has: absent means the newest rows.
    after: Option<String>,
    /// How long the read may wait for a row: absent means no wait.
    wait: Option<String>,
    /// The oldest row the client holds: the page below it for the
    /// "Show older messages" button; a value that does not parse reads as
    /// absent, like `after`.
    before: Option<String>,
}

/// The chat routes , merged into the router's `protected` part: the read the page polls, the send, the press, the upload and the
/// file route.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/chat/messages", get(messages))
        .route("/chat/press", post(press))
        .merge(
            Router::new()
                .route("/chat/send", post(send))
                .layer(DefaultBodyLimit::max(SEND_BODY_LIMIT)),
        )
        .merge(crate::chat::upload::routes())
}

/// `GET /chat/messages?after=<seq>&wait=<secs>`: the conversation from `after` on.
/// With no `after`: the channel's highest `seq` first, then the newest
/// [`json::FIRST_POLL_ROWS`] rows, and that `seq` — a row that commits between the
/// two reads simply comes back on the next poll; the answer carries `more`.
/// With one: the rows after it and their own `seq`, or the request's when none came.
/// An empty answer waits up to `wait` seconds, one read every [`json::POLL_STEP`],
/// for the first row. `?before=<id>` answers the page of older rows below
/// that id — see [`older`] — and never moves the poll's cursor.
async fn messages(
    State(state): State<WebState>,
    params: Result<Query<PollQuery>, QueryRejection>,
) -> Response {
    if state.chat().is_none() {
        return json::not_running();
    }
    let params = match params {
        Ok(Query(params)) => params,
        Err(_) => return json::bad_body(),
    };
    let outbox = state.deps.store.clone();
    let channel = json::channel();
    if let Some(before_id) = params
        .before
        .as_deref()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
    {
        return match older(&outbox, &channel, before_id).await {
            Ok(answer) => answer,
            Err(error) => store_failure(error),
        };
    }
    let after = params
        .after
        .as_deref()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let wait = json::clamp_wait(params.wait.as_deref().unwrap_or(""));
    let mut pair = match read(&outbox, &channel, after).await {
        Ok(pair) => pair,
        Err(error) => return store_failure(error),
    };
    let started = tokio::time::Instant::now();
    while pair.0.is_empty() && !wait.is_zero() && started.elapsed() < wait {
        tokio::time::sleep(json::POLL_STEP).await;
        match read(&outbox, &channel, after).await {
            Ok(next) => pair = next,
            Err(error) => return store_failure(error),
        }
    }
    if after <= 0 {
        // The first poll carries `more`: whether older rows are
        // behind the page it answers.
        let more = match older_than(&outbox, &channel, &pair.0).await {
            Ok(more) => more,
            Err(error) => return store_failure(error),
        };
        return json::first_answer(pair.0, pair.1, more);
    }
    json::answer(pair.0, pair.1)
}

/// One read of the conversation: the rows and the `seq` to answer with, as
/// [`messages`] spells it for `after` above.
async fn read(
    outbox: &Arc<dyn Store>,
    channel: &ChannelRef,
    after: i64,
) -> Result<(Vec<AppMessage>, i64), StoreError> {
    let name = channel.0.as_str();
    if after <= 0 {
        let max = outbox.app_max_seq(name).await?;
        let rows = outbox
            .app_messages_recent(name, json::FIRST_POLL_ROWS)
            .await?;
        Ok((rows, max))
    } else {
        let rows = outbox
            .app_messages_after(name, after, json::AFTER_POLL_ROWS)
            .await?;
        let seq = rows.last().map(|row| row.seq).unwrap_or(after);
        Ok((rows, seq))
    }
}

/// One page of older rows: the newest [`json::BEFORE_ROWS`] rows below
/// `before_id`, ascending, and [`older_than`] for the `more` flag. The answer
/// carries no `seq`: the poll's cursor never moves on a before answer.
async fn older(
    outbox: &Arc<dyn Store>,
    channel: &ChannelRef,
    before_id: i64,
) -> Result<Response, StoreError> {
    let rows = outbox
        .app_messages_before(channel.0.as_str(), before_id, json::BEFORE_ROWS)
        .await?;
    let more = older_than(outbox, channel, &rows).await?;
    Ok(json::older_answer(rows, more))
}

/// Whether the channel holds a row older than the oldest of `rows`:
/// the first poll's and the before answer's `more`. Nothing in `rows` means
/// nothing older than them at all, so `false`.
async fn older_than(
    outbox: &Arc<dyn Store>,
    channel: &ChannelRef,
    rows: &[AppMessage],
) -> Result<bool, StoreError> {
    match rows.first() {
        None => Ok(false),
        Some(first) => Ok(!outbox
            .app_messages_before(channel.0.as_str(), first.id, 1)
            .await?
            .is_empty()),
    }
}

/// A store failure on a read: `500` with a fixed JSON sentence, the cause to the
/// server log only.
fn store_failure(error: StoreError) -> Response {
    tracing::warn!("web: chat read failed: {error}");
    json::error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not read the conversation",
    )
}

/// The body limit of `POST /chat/send`: 64 KiB — the message is at most
/// [`MAX_TEXT_CHARS`] characters plus the JSON's own bytes.
const SEND_BODY_LIMIT: usize = 64 * 1024;

/// `{"text":"…","key":"…"}` of the send route; `key` is the browser's message key, a UUID or absent.
#[derive(Deserialize)]
struct SendBody {
    /// The user's words, as typed.
    text: String,
    /// The message key, when the browser has one for this message.
    #[serde(default)]
    key: Option<String>,
}

/// The send and upload's `key`: trimmed, a UUID or the fixed `400` —
/// a key that is not a UUID is never stored.
pub(crate) fn message_key(raw: Option<String>) -> Result<Option<String>, Response> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let raw = raw.trim();
    if !valid_message_key(raw) {
        return Err(json::error(StatusCode::BAD_REQUEST, json::BAD_KEY));
    }
    Ok(Some(raw.to_string()))
}

/// `{"message":<id>,"button":"<id>"}` of the press route.
#[derive(Deserialize)]
struct PressBody {
    /// The row the button is on.
    message: i64,
    /// The button's id: [`ButtonAction::encode`](letopis_core::chat::ButtonAction::encode).
    button: String,
}

/// `POST /chat/send`: `{"text":"…","key":"…"}` into the normal intake, through the
/// inbound helper. Empty text is `400` "nothing to send", text over
/// [`MAX_TEXT_CHARS`] characters is `400` with the cap in it, a key that is not a
/// UUID is `400` and a known key whose row says other words is `409`
/// with the browser's sentence. The call runs in a task of its own, so a request
/// the browser drops does not cut the user's message off half-way.
async fn send(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    headers: HeaderMap,
    body: Result<Json<SendBody>, JsonRejection>,
) -> Response {
    if csrf::check(&current, json::csrf_header(&headers)).is_err() {
        return json::stale();
    }
    let Ok(Json(body)) = body else {
        return json::bad_body();
    };
    let text = body.text;
    if text.trim().is_empty() {
        return json::error(StatusCode::BAD_REQUEST, "nothing to send");
    }
    if text.trim().chars().count() > MAX_TEXT_CHARS {
        return json::error(
            StatusCode::BAD_REQUEST,
            &format!("text is over {MAX_TEXT_CHARS} characters"),
        );
    }
    let key = match message_key(body.key) {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    let Some(inbound) = state.chat() else {
        return json::not_running();
    };
    let inbound = inbound.clone();
    let channel = json::channel();
    let bytes = text.len();
    let row = match tokio::spawn(async move {
        inbound
            .send(&channel, &text, Vec::new(), key.as_deref())
            .await
    })
    .await
    {
        Ok(Ok(row)) => row,
        Ok(Err(error)) => return send_failure(&error),
        Err(_) => return task_died("send", "could not save the message"),
    };
    tracing::debug!(bytes, "web: chat send");
    json::created(json::message_json(&row))
}

/// `POST /chat/press`: `{"message":<id>,"button":"<id>"}` — the button must be on
/// the message (the helper checks it), and the press arrives through the poll. The
/// call runs in a task of its own, like the send.
async fn press(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    headers: HeaderMap,
    body: Result<Json<PressBody>, JsonRejection>,
) -> Response {
    if csrf::check(&current, json::csrf_header(&headers)).is_err() {
        return json::stale();
    }
    let Ok(Json(body)) = body else {
        return json::bad_body();
    };
    let Some(inbound) = state.chat() else {
        return json::not_running();
    };
    let inbound = inbound.clone();
    let channel = json::channel();
    let button = body.button;
    let pressed =
        tokio::spawn(async move { inbound.press(&channel, body.message, &button).await }).await;
    match pressed {
        Ok(Ok(())) => json::accepted(),
        Ok(Err(error)) => press_failure(&error),
        Err(_) => task_died("press", "could not press the button"),
    }
}

/// What a send the helper refused answers: nothing to send is the same `400` the
/// route checks first, other words under a known key is the `409` the browser
/// shows as it is, anything else is the fixed `500` with the cause to
/// the log.
pub(crate) fn send_failure(error: &AppSendError) -> Response {
    match error {
        AppSendError::Empty => json::error(StatusCode::BAD_REQUEST, "nothing to send"),
        AppSendError::WordsDiffer => json::error(StatusCode::CONFLICT, &error.to_string()),
        _ => {
            log_failure("send", error);
            json::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save the message",
            )
        }
    }
}

/// What a press the helper refused answers: an unknown message is `404`, a button the
/// message does not carry is `409` (a stale page), anything else the fixed `500`.
fn press_failure(error: &AppSendError) -> Response {
    let status = match error {
        AppSendError::NoSuchMessage => StatusCode::NOT_FOUND,
        AppSendError::NoSuchButton => StatusCode::CONFLICT,
        _ => {
            log_failure("press", error);
            return json::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not press the button",
            );
        }
    };
    json::error(status, &error.to_string())
}

/// What a refused call logs: the store's own error when the refusal came from the
/// store — the inner `StoreError`, whose words name the record — and the refusal's
/// words otherwise. The user's text never reaches the log.
fn log_failure(context: &str, error: &AppSendError) {
    match error {
        AppSendError::Store(store) => tracing::warn!("web: chat {context} failed: {store}"),
        other => tracing::warn!("web: chat {context} failed: {other}"),
    }
}

/// The task behind a call died: `text` is the route's own fixed sentence (a press
/// could not press, a write could not save), nothing of the request logged.
pub(crate) fn task_died(context: &str, text: &str) -> Response {
    tracing::warn!("web: chat {context} task died");
    json::error(StatusCode::INTERNAL_SERVER_ERROR, text)
}
