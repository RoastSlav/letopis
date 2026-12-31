//! The chat routes' HTTP tests: the polling read, the send, the upload,
//! the press and the file route, over a memory store and a fake handler.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderValue, Method, StatusCode};
use letopis_core::capture::FileRef;
use letopis_core::chat::{AnswerLine, Button, ButtonAction, CardAction, ChannelRef, Inbound};
use letopis_core::error::FileError;
use letopis_core::ids::ItemId;
use letopis_core::ports::{
    AppDirection, AppMessage, AppOutbox, Clock, FileStore, InboundHandler, NewAppMessage,
};
use letopis_testkit::{Hook, HookedStore};
use serde_json::Value;
use support::{
    App, TestFiles, app, app_with_chat, app_with_outbox, body_text, json_of, login, send, send_bare,
};

/// The one conversation the routes read (call).
const CHANNEL: &str = "app:owner";

/// A handler that records every event it gets.
#[derive(Default)]
struct RecordingHandler {
    events: Mutex<Vec<Inbound>>,
}

impl RecordingHandler {
    /// Every event it has taken.
    fn events(&self) -> Vec<Inbound> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait]
impl InboundHandler for RecordingHandler {
    async fn handle(&self, event: Inbound) {
        self.events.lock().unwrap().push(event);
    }
}

/// A handler that tells the test when its event arrived and when it is over (the
/// dropped-request test): it waits a little between the two.
#[derive(Default)]
struct WatchedHandler {
    events: Mutex<Vec<Inbound>>,
    started: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    done: Option<tokio::sync::mpsc::UnboundedSender<()>>,
}

impl WatchedHandler {
    /// The handler with the two signal channels.
    fn watching(
        started: tokio::sync::mpsc::UnboundedSender<()>,
        done: tokio::sync::mpsc::UnboundedSender<()>,
    ) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            started: Some(started),
            done: Some(done),
        }
    }

    /// Every event it has taken.
    fn events(&self) -> Vec<Inbound> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait]
impl InboundHandler for WatchedHandler {
    async fn handle(&self, event: Inbound) {
        self.events.lock().unwrap().push(event);
        if let Some(started) = &self.started {
            let _ = started.send(());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(done) = &self.done {
            let _ = done.send(());
        }
    }
}

/// A handler that holds its event until the test releases it: the
/// two-sends-at-once test needs the first send inside the handler while the second
/// arrives with the same key. A second run would wait for a release that never
/// comes; the timeout keeps the test from hanging, and the event count tells.
struct GatedHandler {
    events: Mutex<Vec<Inbound>>,
    started: tokio::sync::mpsc::UnboundedSender<()>,
    release: Arc<tokio::sync::Notify>,
}

impl GatedHandler {
    /// Every event it has taken.
    fn events(&self) -> Vec<Inbound> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait]
impl InboundHandler for GatedHandler {
    async fn handle(&self, event: Inbound) {
        self.events.lock().unwrap().push(event);
        let _ = self.started.send(());
        let _ = tokio::time::timeout(Duration::from_secs(5), self.release.notified()).await;
    }
}

/// A chat app over the given handler and an empty file store.
async fn chat_app(handler: Arc<RecordingHandler>) -> App {
    chat_app_with(handler, Arc::new(TestFiles::default())).await
}

/// A chat app over the given handler and file store.
async fn chat_app_with(handler: Arc<RecordingHandler>, files: Arc<TestFiles>) -> App {
    let base = app().await;
    app_with_chat(&base, handler, files)
}

/// A session's cookie and CSRF token.
async fn session(app: &App) -> (String, String) {
    login(app).await
}

/// A request with the session cookie and the JSON routes' CSRF header.
fn request(token: &str, csrf: &str, method: Method, uri: &str, body: Body) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .header("x-csrf-token", HeaderValue::from_str(csrf).unwrap())
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap()
}

/// One request through the app, the body as JSON.
async fn json(app: &App, token: &str, csrf: &str, method: Method, uri: &str, body: Body) -> Value {
    let response = send(&app.router, request(token, csrf, method, uri, body)).await;
    assert_eq!(response.status(), StatusCode::OK);
    json_of(response).await
}

/// One row of the conversation, as the store holds it.
async fn row(app: &App, text: &str) -> AppMessage {
    app.store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: text.to_string(),
                buttons: Vec::new(),
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            app.clock.now(),
        )
        .await
        .unwrap()
}

/// The rows the poll answered, in order.
fn texts(value: &Value) -> Vec<String> {
    value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap().to_string())
        .collect()
}

/// 1. The first poll answers the newest rows in conversation order, and the
/// channel's own highest `seq`.
#[tokio::test]
async fn messages_returns_the_newest_in_order() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let mut expected = Vec::new();
    for text in ["one", "two", "three"] {
        expected.push(row(&app, text).await.text);
    }
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(texts(&value), expected);
    assert_eq!(value["seq"], 3);
    assert_eq!(value["messages"][0]["direction"], "out");
}

/// 2. The first poll returns at most 50 rows, but answers the channel's highest
/// `seq` — not the highest among the rows it returned.
#[tokio::test]
async fn the_first_poll_answers_the_channels_max_seq() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    for index in 0..60 {
        row(&app, &format!("row {index}")).await;
    }
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(value["messages"].as_array().unwrap().len(), 50);
    assert_eq!(value["seq"], 60);
}

/// 3. With an `after`, only the rows after it come: a new row and an old row that
/// was edited (a new `seq`) both do.
#[tokio::test]
async fn after_returns_only_newer_and_changed_rows() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let old = row(&app, "the old one").await;
    let second = row(&app, "the second").await;
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?after={}", second.seq),
        Body::empty(),
    )
    .await;
    assert!(texts(&value).is_empty(), "nothing came after that seq");
    assert_eq!(value["seq"], second.seq);
    app.store
        .edit_app_message(old.id, Some("edited"), &[], app.clock.now())
        .await
        .unwrap();
    row(&app, "the new one").await;
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?after={}", second.seq),
        Body::empty(),
    )
    .await;
    assert_eq!(texts(&value), ["edited", "the new one"]);
    assert_eq!(value["seq"], 4);
}

/// Older rows come in pages. The first poll says `more` when
/// older rows are behind it; `?before=<id>` answers the newest page below that
/// id, ascending, with no `seq` — the poll's cursor never moves — and `more`
/// says whether another page is behind it.
#[tokio::test]
async fn older_rows_come_in_pages() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let mut rows = Vec::new();
    for index in 0..120 {
        rows.push(row(&app, &format!("row {index}")).await);
    }
    // The first poll: the newest 50, `more` true, the channel's highest seq.
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(value["messages"].as_array().unwrap().len(), 50);
    assert_eq!(value["more"], true);
    assert_eq!(value["seq"], 120);
    let first_id = value["messages"][0]["id"].as_i64().unwrap();
    assert_eq!(first_id, rows[70].id);
    // One page below it: rows 20..69, ascending, `more` true, no poll seq.
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?before={first_id}"),
        Body::empty(),
    )
    .await;
    let expected: Vec<String> = (20..=69).map(|index| format!("row {index}")).collect();
    assert_eq!(texts(&value), expected);
    assert_eq!(value["more"], true);
    assert!(value.get("seq").is_none(), "no poll seq on a before answer");
    // The next page: rows 0..19, `more` false.
    let second_id = value["messages"][0]["id"].as_i64().unwrap();
    assert_eq!(second_id, rows[20].id);
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?before={second_id}"),
        Body::empty(),
    )
    .await;
    let expected: Vec<String> = (0..=19).map(|index| format!("row {index}")).collect();
    assert_eq!(texts(&value), expected);
    assert_eq!(value["more"], false);
    // Below the very first row: nothing at all, `more` false.
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?before={}", rows[0].id),
        Body::empty(),
    )
    .await;
    assert!(texts(&value).is_empty());
    assert_eq!(value["more"], false);
}

/// the edges of `more` — the first answer with 0
/// rows and with exactly 50 says false, 51 says true and the page below holds
/// the one older row and says false; a before page of exactly 50 with nothing
/// behind it says false.
#[tokio::test]
async fn the_edges_of_more() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    // 0 rows: no rows and no more.
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert!(texts(&value).is_empty());
    assert_eq!(value["more"], false);
    // Exactly 50: nothing older behind them, more false.
    let mut rows = Vec::new();
    for index in 0..50 {
        rows.push(row(&app, &format!("row {index}")).await);
    }
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(value["messages"].as_array().unwrap().len(), 50);
    assert_eq!(value["more"], false);
    // 51: one older row behind, more true; the page below holds it, false.
    rows.push(row(&app, "row 50").await);
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(value["more"], true);
    let first_id = value["messages"][0]["id"].as_i64().unwrap();
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?before={first_id}"),
        Body::empty(),
    )
    .await;
    assert_eq!(texts(&value), ["row 0"]);
    assert_eq!(value["more"], false);
    // A before page of exactly 50 with nothing behind it: false.
    for index in 51..101 {
        rows.push(row(&app, &format!("row {index}")).await);
    }
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?before={}", rows[50].id),
        Body::empty(),
    )
    .await;
    assert_eq!(value["messages"].as_array().unwrap().len(), 50);
    let texts = texts(&value);
    assert_eq!(texts.first().unwrap(), "row 0");
    assert_eq!(texts.last().unwrap(), "row 49");
    assert_eq!(value["more"], false);
}

/// 4. A wait holds the read only until a row arrives: well before the 25 s clamp.
#[tokio::test]
async fn wait_returns_early_when_a_row_arrives() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let store = app.store.clone();
    let at = app.clock.now();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        store
            .add_app_message(
                NewAppMessage {
                    channel: ChannelRef::app("owner"),
                    direction: AppDirection::Out,
                    text: "late".to_string(),
                    buttons: Vec::new(),
                    lines: Vec::new(),
                    images: Vec::new(),
                    reply_to: None,
                },
                at,
            )
            .await
            .unwrap();
    });
    let started = std::time::Instant::now();
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages?wait=2",
        Body::empty(),
    )
    .await;
    assert_eq!(texts(&value), ["late"]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the read came back early: {:?}",
        started.elapsed()
    );
}

/// 5. A `wait` is clamped to 25 seconds; a value that is not a number waits no time.
#[test]
fn wait_is_clamped_to_25() {
    assert_eq!(
        letopis_web::chat::json::clamp_wait("999"),
        Duration::from_secs(25)
    );
    assert_eq!(
        letopis_web::chat::json::clamp_wait("3"),
        Duration::from_secs(3)
    );
    assert_eq!(
        letopis_web::chat::json::clamp_wait("nonsense"),
        Duration::ZERO
    );
}

/// 6. A row's JSON drops an image whose sha is not 64 lowercase hex characters.
#[test]
fn message_json_drops_images_that_are_not_a_sha() {
    let real = "a".repeat(64);
    let row = AppMessage {
        id: 1,
        seq: 1,
        channel: ChannelRef::app("owner"),
        direction: AppDirection::Out,
        text: "the answer".to_string(),
        buttons: Vec::new(),
        lines: Vec::new(),
        images: vec![
            real.clone(),
            "not-a-sha".to_string(),
            "A".repeat(64),
            String::new(),
        ],
        reactions: Vec::new(),
        reply_to: None,
        at: jiff::Timestamp::UNIX_EPOCH,
        updated_at: jiff::Timestamp::UNIX_EPOCH,
        handled_at: None,
    };
    let value = letopis_web::chat::json::message_json(&row);
    assert_eq!(value["images"], serde_json::json!([real]));
    assert_eq!(value["direction"], "out");
    assert_eq!(value["at"], "1970-01-01T00:00:00Z");
    assert_eq!(value["reply_to"], serde_json::Value::Null);
}

/// 7. The text comes back byte for byte after JSON decoding: markup and quotes are
/// data, escaped only as JSON (never HTML).
#[tokio::test]
async fn the_json_text_is_raw_and_escaped_only_as_json() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let raw = "<script>alert(1)</script> and \"quotes\"";
    app.store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: raw.to_string(),
                buttons: vec![Button {
                    label: raw.to_string(),
                    action: ButtonAction::Card {
                        item: ItemId::new(),
                        action: CardAction::Done,
                    },
                }],
                lines: vec![AnswerLine {
                    kind: letopis_core::chat::LineKind::Estimate,
                    text: raw.to_string(),
                }],
                images: Vec::new(),
                reply_to: None,
            },
            app.clock.now(),
        )
        .await
        .unwrap();
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    let row = &value["messages"][0];
    assert_eq!(row["text"], raw);
    assert_eq!(row["lines"][0]["text"], raw);
    assert_eq!(row["lines"][0]["kind"], "estimate");
    assert_eq!(row["buttons"][0]["label"], raw);
    // On the wire the quotes are escaped as JSON only: no HTML entity, no raw quote.
    let response = send(
        &app.router,
        request(&token, &csrf, Method::GET, "/chat/messages", Body::empty()),
    )
    .await;
    let wire = body_text(response).await;
    assert!(wire.contains("\\\"quotes\\\""), "escaped as JSON: {wire}");
    assert!(!wire.contains("\"quotes\""), "never raw: {wire}");
    // The reactions ride the row and come back the same way.
    app.store
        .set_app_reaction(row["id"].as_i64().unwrap(), raw, true, app.clock.now())
        .await
        .unwrap();
    let value = json(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Body::empty(),
    )
    .await;
    assert_eq!(value["messages"][0]["reactions"], serde_json::json!([raw]));
}

/// 8. Without a session the read redirects to the login page, like every protected
/// route (middleware).
#[tokio::test]
async fn without_a_session_it_redirects_to_login() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let response = send(
        &app.router,
        request("", "", Method::GET, "/chat/messages", Body::empty()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/login")
    );
}

/// 9. With no chat helper wired, all five `/chat*` routes are the 503 JSON.
#[tokio::test]
async fn without_a_chat_helper_it_is_503() {
    let app = app().await;
    let (token, csrf) = session(&app).await;
    let sha = "a".repeat(64);
    let cases = [
        (Method::GET, "/chat/messages", Body::empty()),
        (Method::POST, "/chat/send", Body::from(r#"{"text":"milk"}"#)),
        (
            Method::POST,
            "/chat/press",
            Body::from(r#"{"message":1,"button":"c:x:done"}"#),
        ),
        (
            Method::POST,
            "/chat/upload",
            Body::from(form_body(&[file_part("a.txt", "text/plain", &[1])])),
        ),
        (Method::GET, &format!("/chat/file/{sha}"), Body::empty()),
    ];
    for (method, uri, body) in cases {
        let response = send(
            &app.router,
            request(&token, &csrf, method.clone(), uri, body),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {uri}"
        );
        let value: Value = serde_json::from_str(&body_text(response).await).unwrap();
        assert_eq!(
            value["error"], "the app chat is not running",
            "{method} {uri}"
        );
    }
}

/// A POST of a JSON body: the answer's status and its JSON.
async fn post_json(
    app: &App,
    token: &str,
    csrf: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = send(
        &app.router,
        request(token, csrf, Method::POST, uri, Body::from(body.to_string())),
    )
    .await;
    let status = response.status();
    let text = body_text(response).await;
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"));
    (status, value)
}

/// 10. The send stores the row and hands the typed text on (helper).
#[tokio::test]
async fn send_stores_the_row_and_hands_the_text_on() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk and bread" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["message"]["text"], "milk and bread");
    assert_eq!(value["message"]["direction"], "in");
    let Inbound::Message {
        channel,
        text,
        files,
        ..
    } = &handler.events()[0]
    else {
        panic!("a message");
    };
    assert_eq!(channel.0, CHANNEL);
    assert_eq!(text, "milk and bread");
    assert!(files.is_empty());
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows[0].text, "milk and bread");
}

/// 11. Empty text and text over the engine's cap are refused before anything is
/// stored, each with its own fixed sentence.
#[tokio::test]
async fn send_rejects_empty_and_overlong_text() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "   " }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "nothing to send");
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "x".repeat(letopis_engine::api_writes::MAX_TEXT_CHARS + 1) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "text is over 8000 characters");
    assert!(handler.events().is_empty(), "nothing was handed on");
    assert!(
        app.store
            .app_messages_recent(CHANNEL, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 11b. A repeated send with one key runs the handler once: the second
/// send gets the row the first one filed back, and the handler never runs twice.
#[tokio::test]
async fn a_repeated_send_runs_the_handler_once() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let key = "33333333-3333-4333-8333-333333333333";
    let body = serde_json::json!({ "text": "milk and bread", "key": key });
    let (status, first) = post_json(&app, &token, &csrf, "/chat/send", body.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second) = post_json(&app, &token, &csrf, "/chat/send", body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        second["message"]["id"], first["message"]["id"],
        "the same row comes back"
    );
    assert_eq!(handler.events().len(), 1, "the handler ran once");
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "the channel holds one row");
}

/// 11c. Two sends at once with one key run the handler once: the second
/// waits for the first's key lock and then sees the row handled.
#[tokio::test]
async fn two_sends_at_once_with_one_key_run_the_handler_once() {
    let base = app().await;
    let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let handler = Arc::new(GatedHandler {
        events: Mutex::new(Vec::new()),
        started: started_tx,
        release: release.clone(),
    });
    let app = app_with_chat(&base, handler.clone(), Arc::new(TestFiles::default()));
    let (token, csrf) = session(&app).await;
    let key = r#"{"text":"milk","key":"66666666-6666-4666-8666-666666666666"}"#;
    let first_request = request(&token, &csrf, Method::POST, "/chat/send", Body::from(key));
    let second_request = request(&token, &csrf, Method::POST, "/chat/send", Body::from(key));
    let router = app.router.clone();
    let first = tokio::spawn(async move { send(&router, first_request).await });
    tokio::time::timeout(Duration::from_secs(5), started.recv())
        .await
        .expect("the handler started")
        .expect("a signal");
    let router = app.router.clone();
    let second = tokio::spawn(async move { send(&router, second_request).await });
    release.notify_one();
    let one = first.await.expect("the first send answers");
    let two = second.await.expect("the second send answers");
    assert_eq!(one.status(), StatusCode::CREATED);
    assert_eq!(two.status(), StatusCode::CREATED);
    let one = json_of(one).await;
    let two = json_of(two).await;
    assert_eq!(
        one["message"]["id"], two["message"]["id"],
        "the same row comes back"
    );
    assert_eq!(handler.events().len(), 1, "the handler ran once");
}

/// 11d. A row that was never handled is handled on resend: the row filed
/// without a handler — a crash between filing and marking — runs the handler once
/// more on a resend with its key, and a send after that sees it handled.
#[tokio::test]
async fn a_row_that_was_never_handled_is_handled_on_resend() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let key = "77777777-7777-4777-8777-777777777777";
    let filed = app
        .store
        .add_app_message_keyed(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::In,
                text: "milk and bread".to_string(),
                buttons: Vec::new(),
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            Some(key),
            app.clock.now(),
        )
        .await
        .unwrap()
        .0;
    assert_eq!(filed.handled_at, None, "filed, never handled");
    let body = serde_json::json!({ "text": "milk and bread", "key": key });
    let (status, value) = post_json(&app, &token, &csrf, "/chat/send", body.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        value["message"]["id"], filed.id,
        "the resend is the filed row"
    );
    assert_eq!(handler.events().len(), 1, "the handler ran on the resend");
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "no second row");
    assert!(rows[0].handled_at.is_some(), "the row is handled now");
    let (status, value) = post_json(&app, &token, &csrf, "/chat/send", body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["message"]["id"], filed.id);
    assert_eq!(handler.events().len(), 1, "handled now, never again");
}

/// 11e. A key that is not a UUID is a 400, on the send and on the
/// upload, and nothing is stored or handled.
#[tokio::test]
async fn a_key_that_is_not_a_uuid_is_400() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk", "key": "nope" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "that key is not valid");
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("voice.webm", "audio/webm", &[1, 2, 3]),
            text_part("key", "nope"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "that key is not valid");
    assert!(handler.events().is_empty(), "nothing was handed on");
    assert!(
        app.store
            .app_messages_recent(CHANNEL, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 11f. A known key whose row says other words is a 409 with the browser's
/// sentence: nothing is stored and the handler does not run again.
#[tokio::test]
async fn a_known_key_with_other_words_is_409() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let key = "88888888-8888-4888-8888-888888888888";
    let (status, _) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk", "key": key }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "bread", "key": key }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        value["error"],
        "That message was already sent with other words."
    );
    assert_eq!(handler.events().len(), 1, "the handler ran once");
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "the other words were not stored");
    assert_eq!(rows[0].text, "milk");
}

/// 11g. The upload's `key` field: the same recording uploaded twice with
/// one key files one row and runs the handler once.
#[tokio::test]
async fn an_upload_with_a_key_files_once() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let parts = &[
        file_part("voice.webm", "audio/webm", &[1, 2, 3]),
        text_part("key", "99999999-9999-4999-8999-999999999999"),
    ];
    let (status, first) = upload_call(&app, &token, &csrf, parts).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second) = upload_call(&app, &token, &csrf, parts).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        second["message"]["id"], first["message"]["id"],
        "the same row comes back"
    );
    assert_eq!(handler.events().len(), 1, "the handler ran once");
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "the channel holds one row");
}

/// 11h. A failed mark still answers the row: the message is
/// saved and the handler ran, so a mark that fails is tried once more and then
/// warned about — never a 500 that makes the user send again and file a second
/// capture.
#[tokio::test]
async fn a_failed_mark_still_answers_the_row() {
    let handler = Arc::new(RecordingHandler::default());
    let base = app().await;
    let hooked = Arc::new(HookedStore::new(base.store.clone(), |name| {
        if name == "mark_app_message_handled" {
            Hook::Fail(letopis_core::error::StoreError::Backend(
                "mark failed".to_string(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let app = app_with_outbox(
        &base,
        hooked,
        handler.clone(),
        Arc::new(TestFiles::default()),
    );
    let (token, csrf) = session(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk", "key": "11111111-1111-4111-8111-111111111111" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the row is answered, not refused"
    );
    assert_eq!(value["message"]["text"], "milk");
    assert_eq!(handler.events().len(), 1, "the handler ran once");
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "one row");
}

/// 12. A POST without the CSRF token header is 403: the session is live, the
/// request is not.
#[tokio::test]
async fn a_post_without_the_csrf_token_header_is_403() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, _csrf) = session(&app).await;
    let mut req = request(
        &token,
        "",
        Method::POST,
        "/chat/send",
        Body::from(r#"{"text":"milk"}"#),
    );
    req.headers_mut().remove("x-csrf-token");
    let response = send(&app.router, req).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // The refusal is JSON, never the error layer's page.
    let value = json_of(response).await;
    assert_eq!(value["error"], "this page is out of date, reload it");
    assert!(
        app.store
            .app_messages_recent(CHANNEL, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 12b. A query key the read route takes twice is the same 400 JSON: the extractor's
/// rejection never reaches the page.
#[tokio::test]
async fn a_doubled_query_key_is_a_400_json_error() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let response = send(
        &app.router,
        request(
            &token,
            &csrf,
            Method::GET,
            "/chat/messages?wait=1&wait=2",
            Body::empty(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = json_of(response).await;
    assert_eq!(value["error"], "that is not a valid request");
}

/// 13. A POST from a foreign origin is 403 (the origin guard, over everything).
#[tokio::test]
async fn a_post_with_a_foreign_origin_is_403() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let mut req = request(
        &token,
        &csrf,
        Method::POST,
        "/chat/send",
        Body::from(r#"{"text":"milk"}"#),
    );
    req.headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://evil.test"));
    assert_eq!(
        send_bare(&app.router, req).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// The multipart boundary the test forms use.
const BOUNDARY: &str = "--letopis-test-boundary";

/// One part of a form: the field name, the file name (`None`: a plain value), the
/// part's content type (`None`: none) and the bytes.
struct Part<'a> {
    /// The field's name.
    name: &'a str,
    /// The part's file name, when it is a file part.
    file_name: Option<&'a str>,
    /// The part's content type.
    content_type: Option<&'a str>,
    /// The part's bytes.
    bytes: &'a [u8],
}

/// One text part of a form: the field's name and its value.
fn text_part<'a>(name: &'a str, value: &'a str) -> Part<'a> {
    Part {
        name,
        file_name: None,
        content_type: None,
        bytes: value.as_bytes(),
    }
}

/// One file part of a form: its name, its content type and its bytes.
fn file_part<'a>(name: &'a str, content_type: &'a str, bytes: &'a [u8]) -> Part<'a> {
    Part {
        name: "file",
        file_name: Some(name),
        content_type: Some(content_type),
        bytes,
    }
}

/// One file part with the file name the test wants (`None`: the part carries none).
fn named_file<'a>(file_name: Option<&'a str>, content_type: &'a str, bytes: &'a [u8]) -> Part<'a> {
    Part {
        name: "file",
        file_name,
        content_type: Some(content_type),
        bytes,
    }
}

/// A `multipart/form-data` body with those parts, in order.
fn form_body(parts: &[Part<'_>]) -> Vec<u8> {
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{}\"", part.name).as_bytes(),
        );
        if let Some(file_name) = part.file_name {
            body.extend_from_slice(format!("; filename=\"{file_name}\"").as_bytes());
        }
        body.extend_from_slice(b"\r\n");
        if let Some(content_type) = part.content_type {
            body.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
        }
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(part.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// A `POST /chat/upload` with those parts: the file, the caption and the recording's
/// length are fields of the form, never of the URL (a proxy
/// would log the request line).
fn upload_request(token: &str, csrf: Option<&str>, parts: &[Part<'_>]) -> Request {
    form_request(token, csrf, Body::from(form_body(parts)))
}

/// A `POST /chat/upload` with a body that is already built.
fn form_request(token: &str, csrf: Option<&str>, body: Body) -> Request {
    Request::builder()
        .method(Method::POST)
        .uri("/chat/upload")
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .header(
            "x-csrf-token",
            HeaderValue::from_str(csrf.unwrap_or("")).unwrap(),
        )
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body)
        .unwrap()
}

/// One upload through the app: the answer's status and its JSON.
async fn upload_call(
    app: &App,
    token: &str,
    csrf: &str,
    parts: &[Part<'_>],
) -> (StatusCode, Value) {
    let response = send(&app.router, upload_request(token, Some(csrf), parts)).await;
    let status = response.status();
    let value = json_of(response).await;
    (status, value)
}

/// The bytes of a small PNG: the signature the file route serves.
fn png() -> Vec<u8> {
    vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]
}

/// 14. A voice upload: the part's mime loses its parameters, the file is a voice file
/// with its length, and the caption is the typed text.
#[tokio::test]
async fn upload_makes_a_voice_file_from_audio_with_a_duration() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("voice.webm", "audio/webm;codecs=opus", &[1, 2, 3]),
            text_part("duration", "3"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["message"]["direction"], "in");
    let Inbound::Message { text, files, .. } = &handler.events()[0] else {
        panic!("a message");
    };
    assert_eq!(text, "", "no caption");
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!(file.mime, "audio/webm", "the parameters are cut");
    assert!(file.voice, "an audio mime is a voice note");
    assert_eq!(file.duration_secs, Some(3.0));
    assert_eq!(file.name.as_deref(), Some("voice.webm"));
    assert_eq!(file.bytes, vec![1, 2, 3]);
    let rows = app.store.app_messages_recent(CHANNEL, 10).await.unwrap();
    assert_eq!(rows[0].text, "(voice message)");
}

/// 15. An image and a text document go through too, with the caption as the text.
#[tokio::test]
async fn upload_takes_an_image_and_a_text_file() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, _) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("cat.png", "image/png", &[9, 8, 7]),
            text_part("caption", "look at this"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("note.txt", "text/plain", &[1])],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let Inbound::Message { text, files, .. } = &handler.events()[0] else {
        panic!("a message");
    };
    assert_eq!(text, "look at this");
    assert_eq!(files[0].mime, "image/png");
    assert!(!files[0].voice, "an image is not a voice note");
    assert_eq!(files[0].duration_secs, None);
    let Inbound::Message { files, .. } = &handler.events()[1] else {
        panic!("a message");
    };
    assert_eq!(files[0].mime, "text/plain");
    assert!(!files[0].voice);
}

/// 16. A mime the intake cannot use, and a part with no content type, are 415.
#[tokio::test]
async fn upload_refuses_other_types_with_415() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("a.bin", "application/octet-stream", &[1])],
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(value["error"], "that file type is not accepted");
    let (status, _) = upload_call(
        &app,
        &token,
        &csrf,
        &[Part {
            name: "file",
            file_name: Some("a"),
            content_type: None,
            bytes: &[1],
        }],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "no content type"
    );
}

/// 17. A file over the 12 MiB cap is the same 413 the body limit's answer is.
#[tokio::test]
async fn upload_refuses_over_12_mib_with_413() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let big = vec![0u8; 12 * 1024 * 1024 + 1];
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("big.txt", "text/plain", &big)],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(value["error"], "file is over 12 MiB");
}

/// 18. A 1 MiB upload passes: the global 16 KiB limit does not apply to this route.
#[tokio::test]
async fn a_1_mib_upload_passes_the_global_16_kib_limit() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let big = vec![0u8; 1024 * 1024];
    let (status, _) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("big.txt", "text/plain", &big)],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
}

/// 19. Every bad field is a 400 naming that field.
#[tokio::test]
async fn upload_checks_name_caption_and_duration() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let long_name = "n".repeat(121);
    let long_caption = "c".repeat(letopis_engine::api_writes::MAX_TEXT_CHARS + 1);
    let cases: Vec<(Vec<Part<'_>>, &str)> = vec![
        (vec![file_part("a/b.txt", "text/plain", &[1])], "name"),
        (vec![file_part(&long_name, "text/plain", &[1])], "name"),
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("caption", &long_caption),
            ],
            "caption",
        ),
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("duration", "abc"),
            ],
            "duration",
        ),
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("duration", "601"),
            ],
            "duration",
        ),
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("duration", "-1"),
            ],
            "duration",
        ),
    ];
    for (parts, field) in cases {
        let (status, value) = upload_call(&app, &token, &csrf, &parts).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert!(
            value["error"].as_str().unwrap().contains(field),
            "{field}: {value}"
        );
    }
}

/// 20. A mime with a character a media type may not have is 415, not a 201.
#[tokio::test]
async fn upload_refuses_a_mime_with_odd_characters() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    for mime in [
        "audio/web m",
        "application/",
        "text/plain/extra",
        "image//png",
    ] {
        let (status, _) = upload_call(&app, &token, &csrf, &[file_part("a", mime, &[1])]).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{mime}");
    }
}

/// 21. A file part with no bytes is 400: there is nothing to file.
#[tokio::test]
async fn an_empty_upload_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("a.txt", "text/plain", &[])],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "the file is empty");
}

/// 21b. A form without a `file` part is 400 naming the file.
#[tokio::test]
async fn a_form_without_a_file_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(&app, &token, &csrf, &[text_part("caption", "hi")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(value["error"].as_str().unwrap().contains("file"), "{value}");
}

/// 21c. A second `file` part is 400: one file per upload.
#[tokio::test]
async fn a_second_file_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("a.txt", "text/plain", &[1]),
            file_part("b.txt", "text/plain", &[2]),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(value["error"].as_str().unwrap().contains("file"), "{value}");
}

/// 21d. A field the form does not know is 400.
#[tokio::test]
async fn an_unknown_field_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("a.txt", "text/plain", &[1]),
            text_part("owner", "not a field of this form"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "that is not a valid request");
}

/// 21e. A field the form carries twice is 400 naming it.
#[tokio::test]
async fn a_repeated_field_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("a.txt", "text/plain", &[1]),
            text_part("caption", "first"),
            text_part("caption", "second"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "caption is repeated");
}

/// 21f. A body that is not a form is the same 400 JSON: the extractor's plain
/// rejection never reaches the page.
#[tokio::test]
async fn a_broken_form_body_is_400() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let response = send(
        &app.router,
        Request::builder()
            .method(Method::POST)
            .uri("/chat/upload")
            .header(
                COOKIE,
                HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
            )
            .header("x-csrf-token", HeaderValue::from_str(&csrf).unwrap())
            .body(Body::from("not a form"))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = json_of(response).await;
    assert_eq!(value["error"], "that is not a valid request");
}

/// 22. A body that is not the JSON the route asked for is the same 400 JSON, never
/// axum's plain rejection.
#[tokio::test]
async fn a_malformed_json_body_is_a_400_json_error() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let response = send(
        &app.router,
        request(
            &token,
            &csrf,
            Method::POST,
            "/chat/send",
            Body::from("not json"),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = json_of(response).await;
    assert_eq!(value["error"], "that is not a valid request");
}

/// 23. A press on a button the card carries is forwarded; an unknown message is 404
/// and a button the message does not carry is 409, both with the helper's words.
#[tokio::test]
async fn press_forwards_a_known_button_and_refuses_an_unknown_one() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let action = ButtonAction::Proposal {
        id: letopis_core::ids::ProposalId::new(),
        action: letopis_core::proposal::ProposalDecision::Accept,
    };
    let row = app
        .store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: "the card".to_string(),
                buttons: vec![Button {
                    label: "Accept".to_string(),
                    action,
                }],
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            app.clock.now(),
        )
        .await
        .unwrap();
    let (status, _) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/press",
        serde_json::json!({ "message": row.id, "button": action.encode() }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let Inbound::Button {
        action: pressed,
        message,
        ..
    } = &handler.events()[0]
    else {
        panic!("a button");
    };
    assert_eq!(*pressed, action);
    assert_eq!(message.id, row.id.to_string());
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/press",
        serde_json::json!({ "message": 999_999, "button": action.encode() }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"], "no such message");
    let other = ButtonAction::Proposal {
        id: letopis_core::ids::ProposalId::new(),
        action: letopis_core::proposal::ProposalDecision::Reject,
    };
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/press",
        serde_json::json!({ "message": row.id, "button": other.encode() }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"], "that button is not on the message");
    assert_eq!(handler.events().len(), 1, "only the real press went on");
}

/// 24. The file route serves a PNG and nothing else: no audio blob, no short body,
/// no non-hex sha — and `nosniff` on what it does serve.
#[tokio::test]
async fn file_serves_a_png_only_and_nothing_else() {
    let files = Arc::new(TestFiles::default());
    let app = chat_app_with(Arc::new(RecordingHandler::default()), files.clone()).await;
    let (token, csrf) = session(&app).await;
    let picture = files.put(png(), "image/png", Some("a.png")).await.unwrap();
    let response = send(
        &app.router,
        request(
            &token,
            &csrf,
            Method::GET,
            &format!("/chat/file/{}", picture.sha256),
            Body::empty(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "image/png");
    assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(response.headers()[CACHE_CONTROL], "private, max-age=3600");
    let audio = files
        .put(vec![0xff, 0xfb, 1, 2, 3], "audio/mpeg", None)
        .await
        .unwrap();
    let short = files.put(vec![0x89], "image/png", None).await.unwrap();
    for sha in [
        audio.sha256.as_str(),
        short.sha256.as_str(),
        "not-a-sha",
        &"A".repeat(64),
    ] {
        let response = send(
            &app.router,
            request(
                &token,
                &csrf,
                Method::GET,
                &format!("/chat/file/{sha}"),
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{sha}");
    }
}

/// A card with one button, and the button's action: the press tests' subject.
async fn card_with_button(app: &App) -> (AppMessage, ButtonAction) {
    let action = ButtonAction::Proposal {
        id: letopis_core::ids::ProposalId::new(),
        action: letopis_core::proposal::ProposalDecision::Accept,
    };
    let row = app
        .store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: "the card".to_string(),
                buttons: vec![Button {
                    label: "Accept".to_string(),
                    action,
                }],
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            app.clock.now(),
        )
        .await
        .unwrap();
    (row, action)
}

/// One POST with the session cookie, the CSRF header (`None`: no header at all) and
/// a body: the answer's status and its JSON.
async fn post_with(
    app: &App,
    token: &str,
    csrf: Option<&str>,
    uri: &str,
    body: Body,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .header(CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        builder = builder.header("x-csrf-token", HeaderValue::from_str(csrf).unwrap());
    }
    let response = send(&app.router, builder.body(body).unwrap()).await;
    let status = response.status();
    let value = json_of(response).await;
    (status, value)
}

/// One upload with the session cookie, the CSRF header (`None`: no header at all)
/// and those parts: the answer's status and its JSON.
async fn upload_with(
    app: &App,
    token: &str,
    csrf: Option<&str>,
    parts: &[Part<'_>],
) -> (StatusCode, Value) {
    let response = send(&app.router, upload_request(token, csrf, parts)).await;
    let status = response.status();
    let value = json_of(response).await;
    (status, value)
}

/// The pieces of the dropped-request tests: the app, the watching handler and the
/// handler's two signals.
struct Watched {
    /// The app under test.
    app: App,
    /// The handler that signals.
    handler: Arc<WatchedHandler>,
    /// Fires when the handler has taken an event.
    started: tokio::sync::mpsc::UnboundedReceiver<()>,
    /// Fires when the handler is over.
    done: tokio::sync::mpsc::UnboundedReceiver<()>,
}

impl Watched {
    /// The app over a watching handler and an empty file store.
    async fn new() -> Self {
        let base = app().await;
        let (started_tx, started) = tokio::sync::mpsc::unbounded_channel();
        let (done_tx, done) = tokio::sync::mpsc::unbounded_channel();
        let handler = Arc::new(WatchedHandler::watching(started_tx, done_tx));
        let app = app_with_chat(&base, handler.clone(), Arc::new(TestFiles::default()));
        Self {
            app,
            handler,
            started,
            done,
        }
    }

    /// One request the browser drops once the handler has started (the
    /// routes run the call in a task of its own, so the work finishes anyway) —
    /// the handler's events once it is over.
    async fn dropped(&mut self, request: Request) -> Vec<Inbound> {
        let router = self.app.router.clone();
        let handle = tokio::spawn(async move { send(&router, request).await });
        tokio::time::timeout(Duration::from_secs(5), self.started.recv())
            .await
            .expect("the handler started")
            .expect("a signal");
        handle.abort(); // the browser drops the request
        tokio::time::timeout(Duration::from_secs(5), self.done.recv())
            .await
            .expect("the handler finished")
            .expect("a signal");
        self.handler.events()
    }
}

/// 25. A dropped send still finishes the handler, and the row stays stored.
#[tokio::test]
async fn a_dropped_send_still_finishes_the_handler() {
    let mut watched = Watched::new().await;
    let (token, csrf) = session(&watched.app).await;
    let events = watched
        .dropped(request(
            &token,
            &csrf,
            Method::POST,
            "/chat/send",
            Body::from(r#"{"text":"milk"}"#),
        ))
        .await;
    assert_eq!(events.len(), 1);
    let rows = watched
        .app
        .store
        .app_messages_recent(CHANNEL, 10)
        .await
        .unwrap();
    assert_eq!(rows[0].text, "milk");
}

/// 25b. A dropped press still finishes the handler.
#[tokio::test]
async fn a_dropped_press_still_finishes_the_handler() {
    let mut watched = Watched::new().await;
    let (token, csrf) = session(&watched.app).await;
    let (row, action) = card_with_button(&watched.app).await;
    let events = watched
        .dropped(request(
            &token,
            &csrf,
            Method::POST,
            "/chat/press",
            Body::from(
                serde_json::json!({ "message": row.id, "button": action.encode() }).to_string(),
            ),
        ))
        .await;
    assert_eq!(events.len(), 1);
    let Inbound::Button {
        action: pressed, ..
    } = &events[0]
    else {
        panic!("a button");
    };
    assert_eq!(*pressed, action);
}

/// 25c. A dropped upload still finishes the handler: the file is filed anyway.
#[tokio::test]
async fn a_dropped_upload_still_finishes_the_handler() {
    let mut watched = Watched::new().await;
    let (token, csrf) = session(&watched.app).await;
    let events = watched
        .dropped(upload_request(
            &token,
            Some(&csrf),
            &[file_part("note.txt", "text/plain", b"hello")],
        ))
        .await;
    assert_eq!(events.len(), 1);
    let Inbound::Message { files, .. } = &events[0] else {
        panic!("a message");
    };
    assert_eq!(files[0].bytes, b"hello");
    let rows = watched
        .app
        .store
        .app_messages_recent(CHANNEL, 10)
        .await
        .unwrap();
    assert_eq!(rows[0].text, "(file: note.txt)");
}

/// 26. All three POSTs, with no token and with a wrong one, are the 403 JSON and the
/// handler gets nothing (only the send was tested).
#[tokio::test]
async fn every_post_without_a_token_is_403_json() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, _csrf) = session(&app).await;
    for given in [None, Some("not-the-token")] {
        let (status, value) = post_with(
            &app,
            &token,
            given,
            "/chat/send",
            Body::from(r#"{"text":"milk"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "send {given:?}");
        assert_eq!(value["error"], "this page is out of date, reload it");
        let (status, value) = post_with(
            &app,
            &token,
            given,
            "/chat/press",
            Body::from(r#"{"message":1,"button":"c:x:done"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "press {given:?}");
        assert_eq!(value["error"], "this page is out of date, reload it");
        let (status, value) = upload_with(
            &app,
            &token,
            given,
            &[file_part("a.txt", "text/plain", &[1])],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "upload {given:?}");
        assert_eq!(value["error"], "this page is out of date, reload it");
    }
    assert!(handler.events().is_empty(), "nothing was handed on");
    assert!(
        app.store
            .app_messages_recent(CHANNEL, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// 27. A send of 8000 emoji is within the cap and over the global 16 KiB as JSON:
/// the route's own 64 KiB limit carries it.
#[tokio::test]
async fn a_send_of_8000_emoji_passes_the_64_kib_limit() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let text = "\u{1F600}".repeat(letopis_engine::api_writes::MAX_TEXT_CHARS);
    assert!(text.len() > 16 * 1024, "over the global limit as bytes");
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": text }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["message"]["text"], text);
}

/// 28. The file route serves JPEG, GIF and WebP with their own type, like the PNG.
#[tokio::test]
async fn the_file_route_serves_jpeg_gif_and_webp() {
    let files = Arc::new(TestFiles::default());
    let app = chat_app_with(Arc::new(RecordingHandler::default()), files.clone()).await;
    let (token, csrf) = session(&app).await;
    let jpeg = files
        .put(vec![0xff, 0xd8, 0xff, 0xe0, 1, 2], "image/jpeg", None)
        .await
        .unwrap();
    let gif = files
        .put(b"GIF89a\0\0".to_vec(), "image/gif", None)
        .await
        .unwrap();
    let mut webp = b"RIFF".to_vec();
    webp.extend_from_slice(&[0, 0, 0, 0]);
    webp.extend_from_slice(b"WEBP");
    webp.extend_from_slice(&[1, 2]);
    let webp = files.put(webp, "image/webp", None).await.unwrap();
    for (file, mime) in [
        (&jpeg, "image/jpeg"),
        (&gif, "image/gif"),
        (&webp, "image/webp"),
    ] {
        let response = send(
            &app.router,
            request(
                &token,
                &csrf,
                Method::GET,
                &format!("/chat/file/{}", file.sha256),
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{mime}");
        assert_eq!(response.headers()[CONTENT_TYPE], mime);
    }
}

/// A writer that keeps everything the log says: the tests that
/// check a log line read it back from here.
#[derive(Clone, Default)]
struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'writer> tracing_subscriber::fmt::MakeWriter<'writer> for Buffer {
    type Writer = Buffer;
    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

/// What the log has said so far, as text.
fn logged(buffer: &Buffer) -> String {
    String::from_utf8_lossy(&buffer.0.lock().unwrap()).to_string()
}

/// A log over a buffer, set as the default for this test's thread: the chat routes'
/// warnings land in it.
fn capture() -> (Buffer, tracing::subscriber::DefaultGuard) {
    let buffer = Buffer::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(buffer.clone())
            .finish(),
    );
    (buffer, guard)
}

/// An outbox that refuses every write: the store's own error, to see it in the log
/// (the cause, never the user's text).
struct RefusingOutbox;

#[async_trait]
impl AppOutbox for RefusingOutbox {
    async fn add_app_message(
        &self,
        _: NewAppMessage,
        _: jiff::Timestamp,
    ) -> Result<AppMessage, letopis_core::error::StoreError> {
        Err(letopis_core::error::StoreError::NotFound(
            "app message 4242".to_string(),
        ))
    }
    async fn add_app_message_keyed(
        &self,
        _: NewAppMessage,
        _: Option<&str>,
        _: jiff::Timestamp,
    ) -> Result<(AppMessage, bool), letopis_core::error::StoreError> {
        Err(letopis_core::error::StoreError::NotFound(
            "app message 4242".to_string(),
        ))
    }
    async fn mark_app_message_handled(
        &self,
        _: i64,
        _: jiff::Timestamp,
    ) -> Result<(), letopis_core::error::StoreError> {
        Err(letopis_core::error::StoreError::NotFound(
            "app message 4242".to_string(),
        ))
    }
    async fn app_message(
        &self,
        _: i64,
    ) -> Result<Option<AppMessage>, letopis_core::error::StoreError> {
        Ok(None)
    }
    async fn edit_app_message(
        &self,
        _: i64,
        _: Option<&str>,
        _: &[Button],
        _: jiff::Timestamp,
    ) -> Result<(), letopis_core::error::StoreError> {
        Err(letopis_core::error::StoreError::NotFound(
            "app message".to_string(),
        ))
    }
    async fn set_app_reaction(
        &self,
        _: i64,
        _: &str,
        _: bool,
        _: jiff::Timestamp,
    ) -> Result<(), letopis_core::error::StoreError> {
        Err(letopis_core::error::StoreError::NotFound(
            "app message".to_string(),
        ))
    }
    async fn app_messages_after(
        &self,
        _: &str,
        _: i64,
        _: u32,
    ) -> Result<Vec<AppMessage>, letopis_core::error::StoreError> {
        Ok(Vec::new())
    }
    async fn app_messages_recent(
        &self,
        _: &str,
        _: u32,
    ) -> Result<Vec<AppMessage>, letopis_core::error::StoreError> {
        Ok(Vec::new())
    }
    async fn app_messages_before(
        &self,
        _: &str,
        _: i64,
        _: u32,
    ) -> Result<Vec<AppMessage>, letopis_core::error::StoreError> {
        Ok(Vec::new())
    }
    async fn app_max_seq(&self, _: &str) -> Result<i64, letopis_core::error::StoreError> {
        Ok(0)
    }
}

/// A handler that dies: the task behind the call dies with it (the answer says which route could not do its work).
struct Panicking;

#[async_trait]
impl InboundHandler for Panicking {
    async fn handle(&self, _: Inbound) {
        panic!("the handler died");
    }
}

/// A file store that always fails with an IO error: the file
/// route's 500, not its 404.
struct BrokenFiles;

#[async_trait]
impl FileStore for BrokenFiles {
    async fn put(&self, _: &[u8], _: &str, _: Option<&str>) -> Result<FileRef, FileError> {
        Err(FileError::Io("disk".to_string()))
    }
    async fn get(&self, _: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::Io("disk is gone".to_string()))
    }
}

/// 29. A store failure on a send logs the store's own cause, never the user's text.
#[tokio::test]
async fn a_store_failure_logs_the_cause_not_the_message() {
    let (buffer, _guard) = capture();
    let base = app().await;
    let app = app_with_outbox(
        &base,
        Arc::new(RefusingOutbox),
        Arc::new(RecordingHandler::default()),
        Arc::new(TestFiles::default()),
    );
    let (token, csrf) = session(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk" }),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(value["error"], "could not save the message");
    let text = logged(&buffer);
    assert!(text.contains("4242"), "the store's cause is logged: {text}");
    assert!(!text.contains("milk"), "the owner's text is not: {text}");
}

/// 30. A task that died answers the sentence of the route it was on: a press could
/// not press, a write could not save.
#[tokio::test]
async fn a_task_that_died_says_what_it_could_not_do() {
    let base = app().await;
    let app = app_with_chat(&base, Arc::new(Panicking), Arc::new(TestFiles::default()));
    let (token, csrf) = session(&app).await;
    let (row, action) = card_with_button(&app).await;
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/press",
        serde_json::json!({ "message": row.id, "button": action.encode() }),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(value["error"], "could not press the button");
    let (status, value) = post_json(
        &app,
        &token,
        &csrf,
        "/chat/send",
        serde_json::json!({ "text": "milk" }),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(value["error"], "could not save the message");
}

/// 31. A file store that failed is the fixed 500 JSON with the cause in the log; a
/// file the store does not hold stays the 404.
#[tokio::test]
async fn a_file_store_failure_is_a_500_json() {
    let (buffer, _guard) = capture();
    let base = app().await;
    let mut deps = support::deps(base.store.clone(), base.clock.clone());
    deps.files = Arc::new(BrokenFiles);
    let state = letopis_web::WebState::new(deps, base.service.clone(), base.admin.clone())
        .with_chat(Arc::new(letopis_web::chat::AppInbound::new(
            base.store.clone(),
            Arc::new(RecordingHandler::default()),
            base.clock.clone(),
        )));
    let app = support::with_router(&base, state);
    let (token, csrf) = session(&app).await;
    let sha = "a".repeat(64);
    let response = send(
        &app.router,
        request(
            &token,
            &csrf,
            Method::GET,
            &format!("/chat/file/{sha}"),
            Body::empty(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let value = json_of(response).await;
    assert_eq!(value["error"], "could not read the file");
    let text = logged(&buffer);
    assert!(text.contains("disk is gone"), "the cause is logged: {text}");
}

/// A request over a real connection: the headers, the body written in pieces at
/// `splits` (a pause between them, so the server sees each piece on its own), and the
/// answer's whole raw text (a body that arrives split is the only
/// way to cut a character in half on the wire).
async fn over(
    addr: std::net::SocketAddr,
    method: &str,
    uri: &str,
    headers: &[String],
    body: &[u8],
    splits: &[usize],
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {uri} HTTP/1.1\r\n");
    head.push_str(&format!("Host: {addr}\r\nOrigin: http://{addr}\r\n"));
    for header in headers {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut from = 0;
    for split in splits.iter().chain(std::iter::once(&body.len())) {
        stream.write_all(&body[from..*split]).await.unwrap();
        stream.flush().await.unwrap();
        from = *split;
        if *split < body.len() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap_or_default();
    (status, text)
}

/// A session over the listener: the login POST and the CSRF token of its session.
async fn login_over(addr: std::net::SocketAddr, app: &App) -> (String, String) {
    let form = support::form_body(&[
        ("password", support::PASSWORD),
        ("code", &support::code_now(&app.clock)),
        ("next", "/"),
    ]);
    let (status, raw) = over(
        addr,
        "POST",
        "/login",
        &[String::from(
            "Content-Type: application/x-www-form-urlencoded",
        )],
        form.as_bytes(),
        &[],
    )
    .await;
    assert_eq!(status, 303, "{raw}");
    let cookie = raw
        .split("__Host-letopis_session=")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let view = app
        .service
        .authenticate(&cookie)
        .await
        .unwrap()
        .expect("a live session");
    (cookie, view.csrf_token)
}

/// 32. A caption that arrives split inside a Cyrillic letter and inside an emoji: the
/// bytes are collected before one decode, so the handler gets the exact text.
#[tokio::test]
async fn a_caption_split_inside_a_character_arrives_whole() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn({
        let state = app.state.clone();
        async move {
            let _ = letopis_web::serve(listener, state, std::future::pending()).await;
        }
    });
    let (cookie, csrf) = login_over(addr, &app).await;
    let caption = "Привет \u{1F30D}";
    let body = form_body(&[
        file_part("a.txt", "text/plain", &[1]),
        text_part("caption", caption),
    ]);
    // The splits land inside the first Cyrillic letter and inside the emoji.
    let letter = body
        .windows(2)
        .position(|window| window == "П".as_bytes())
        .unwrap();
    let emoji = body
        .windows(4)
        .position(|window| window == "\u{1F30D}".as_bytes())
        .unwrap();
    let (status, raw) = over(
        addr,
        "POST",
        "/chat/upload",
        &[
            format!("Cookie: __Host-letopis_session={cookie}"),
            format!("X-CSRF-Token: {csrf}"),
            format!("Content-Type: multipart/form-data; boundary={BOUNDARY}"),
        ],
        &body,
        &[letter + 1, emoji + 1],
    )
    .await;
    assert_eq!(status, 201, "{raw}");
    let Inbound::Message { text, .. } = &handler.events()[0] else {
        panic!("a message");
    };
    assert_eq!(text, caption);
}

/// 33. A field the form carries twice is refused even when the first is empty.
#[tokio::test]
async fn a_repeated_field_is_400_even_when_the_first_is_empty() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    for (parts, field) in [
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("caption", ""),
                text_part("caption", "again"),
            ],
            "caption",
        ),
        (
            vec![
                file_part("a.txt", "text/plain", &[1]),
                text_part("duration", ""),
                text_part("duration", "3"),
            ],
            "duration",
        ),
    ] {
        let (status, value) = upload_call(&app, &token, &csrf, &parts).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(value["error"], format!("{field} is repeated"));
    }
}

/// 34. A file over the route's body limit is the same 413 (the
/// body-limit answer had no test — the 12 MiB + 1 case stops in the file's own cap).
#[tokio::test]
async fn a_13_mib_file_part_is_413() {
    let app = chat_app(Arc::new(RecordingHandler::default())).await;
    let (token, csrf) = session(&app).await;
    let big = vec![0u8; 13 * 1024 * 1024];
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[file_part("big.txt", "text/plain", &big)],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(value["error"], "file is over 12 MiB");
}

/// 35. The file part's name: none or empty gets `file`, like a missing one; a control
/// character, `/` or `\` is the 400 naming `name`.
#[tokio::test]
async fn file_names_come_from_the_part() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    for file_name in [None, Some("")] {
        let (status, _) = upload_with(
            &app,
            &token,
            Some(&csrf),
            &[named_file(file_name, "text/plain", &[1])],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{file_name:?}");
    }
    let names: Vec<String> = handler
        .events()
        .iter()
        .map(|event| match event {
            Inbound::Message { files, .. } => files[0].name.clone().unwrap_or_default(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(names, ["file", "file"]);
    // A name with `/` or `\` is the route's 400, naming the field.
    for name in ["a/b.txt", "a\\b.txt"] {
        let (status, value) = upload_with(
            &app,
            &token,
            Some(&csrf),
            &[named_file(Some(name), "text/plain", &[1])],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert!(value["error"].as_str().unwrap().contains("name"), "{value}");
    }
    // A control character never gets past the form's header parser: still a 400.
    let (status, _) = upload_with(
        &app,
        &token,
        Some(&csrf),
        &[named_file(Some("a\u{7}b"), "text/plain", &[1])],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A tab is a control character the form parser lets through, so the route's own
    // check refuses it — the 400 names `name` (leftover).
    let (status, value) = upload_with(
        &app,
        &token,
        Some(&csrf),
        &[named_file(Some("a\tb"), "text/plain", &[1])],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a tab in the name");
    assert!(value["error"].as_str().unwrap().contains("name"), "{value}");
}

/// 36. A caption field whose bytes are not valid UTF-8 is the broken body's 400:
/// the text is decoded once, at the end, and a bad decode never reaches the route
/// (leftover).
#[tokio::test]
async fn a_caption_that_is_not_utf8_is_400() {
    let handler = Arc::new(RecordingHandler::default());
    let app = chat_app(handler.clone()).await;
    let (token, csrf) = session(&app).await;
    let (status, value) = upload_call(
        &app,
        &token,
        &csrf,
        &[
            file_part("a.txt", "text/plain", &[1]),
            Part {
                name: "caption",
                file_name: None,
                content_type: None,
                bytes: &[0xff, 0xfe],
            },
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "that is not a valid request");
    assert!(handler.events().is_empty(), "nothing was handed on");
}
