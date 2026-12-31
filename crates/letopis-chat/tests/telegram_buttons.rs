//! Telegram buttons against a mock Bot API: keyboards, presses, the answers to a press and
//! edits.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use letopis_chat::{BotApi, TelegramGateway, TelegramPoller};
use letopis_core::chat::{
    Button, ButtonAction, CardAction, ChannelRef, Inbound, InteractionRef, MessageRef, Outbound,
};
use letopis_core::error::FileError;
use letopis_core::ids::ItemId;
use letopis_core::ports::{ChatGateway, FileStore, InboundHandler};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "123456:SECRET-TOKEN";
const OWNER: i64 = 42;

#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

struct NoFiles;

#[async_trait]
impl FileStore for NoFiles {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
    ) -> Result<letopis_core::capture::FileRef, FileError> {
        Err(FileError::Io("read-only".to_string()))
    }
    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        Err(FileError::NotFound(sha256.to_string()))
    }
}

fn gateway(server: &MockServer) -> TelegramGateway {
    ring_provider();
    TelegramGateway::new(BotApi::new(&server.uri(), TOKEN), OWNER, Arc::new(NoFiles))
}

/// Answers every call of `method_name` with `{ ok: true, result }`.
async fn mount(server: &MockServer, method_name: &str, result: Value) {
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/{method_name}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": result })),
        )
        .mount(server)
        .await;
}

async fn mount_sent(server: &MockServer, method_name: &str, id: i64) {
    mount(
        server,
        method_name,
        json!({ "message_id": id, "date": 0, "chat": { "id": OWNER, "type": "private" } }),
    )
    .await;
}

fn bodies(requests: &[wiremock::Request], method_name: &str) -> Vec<Value> {
    requests
        .iter()
        .filter(|r| r.url.path().ends_with(method_name))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

fn buttons(n: usize) -> Vec<Button> {
    (0..n)
        .map(|i| Button {
            label: format!("b{i}"),
            action: ButtonAction::Card {
                item: ItemId::new(),
                action: CardAction::Done,
            },
        })
        .collect()
}

fn card(buttons: Vec<Button>, rows: Vec<usize>) -> Outbound {
    let mut out = Outbound::text(ChannelRef("telegram:42".into()), "pick");
    out.buttons = buttons;
    out.button_rows = rows;
    out
}

fn interaction(callback: &str) -> InteractionRef {
    InteractionRef {
        id: format!("telegram:{callback}"),
        token: "42".to_string(),
    }
}

/// The row lengths and `callback_data` of a sent keyboard.
fn layout(markup: &Value) -> Vec<Vec<String>> {
    markup["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|b| b["callback_data"].as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

/// Seven buttons and no rows go out as rows of 5 and 2, each with compact `callback_data`
/// that decodes back to its action; `button_rows` is honoured when it fits.
#[tokio::test]
async fn buttons_become_an_inline_keyboard() {
    let server = MockServer::start().await;
    mount_sent(&server, "sendMessage", 5).await;
    let gateway = gateway(&server);
    let seven = buttons(7);
    let first = gateway.send(card(seven.clone(), vec![])).await;
    let second = gateway.send(card(buttons(3), vec![2, 1])).await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    second.unwrap();
    let posts = bodies(&requests, "sendMessage");
    let rows = layout(&posts[0]["reply_markup"]);
    assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [5, 2]);
    let flat: Vec<&String> = rows.iter().flatten().collect();
    for (data, button) in flat.iter().zip(&seven) {
        assert!(data.len() <= 64);
        assert_eq!(data.as_str(), button.action.encode_compact());
        assert_eq!(ButtonAction::decode(data), Some(button.action));
    }
    assert_eq!(
        posts[0]["reply_markup"]["inline_keyboard"][0][0]["text"],
        "b0"
    );
    let rows = layout(&posts[1]["reply_markup"]);
    assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
}

/// A card with a picture returns the ref of the message that holds the buttons.
#[tokio::test]
async fn a_card_with_a_picture_returns_the_buttoned_message() {
    ring_provider();
    let server = MockServer::start().await;
    mount_sent(&server, "sendMessage", 5).await;
    mount_sent(&server, "sendPhoto", 6).await;
    let files = HashMap::from([("abc".to_string(), vec![1_u8])]);
    struct Some1(HashMap<String, Vec<u8>>);
    #[async_trait]
    impl FileStore for Some1 {
        async fn put(
            &self,
            _: &[u8],
            _: &str,
            _: Option<&str>,
        ) -> Result<letopis_core::capture::FileRef, FileError> {
            Err(FileError::Io("read-only".to_string()))
        }
        async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
            self.0
                .get(sha256)
                .cloned()
                .ok_or_else(|| FileError::NotFound(sha256.to_string()))
        }
    }
    let gateway = TelegramGateway::new(
        BotApi::new(&server.uri(), TOKEN),
        OWNER,
        Arc::new(Some1(files)),
    );
    let mut out = card(buttons(1), vec![]);
    out.images = vec!["abc".to_string()];
    let sent = gateway.send(out).await;
    // The server is dropped before the result's own unwrap and the assert can
    // panic.
    drop(server);
    assert_eq!(sent.unwrap().id, "5");
}

/// `acknowledge` posts `answerCallbackQuery` with the bare callback id and no text.
#[tokio::test]
async fn acknowledge_answers_the_callback() {
    let server = MockServer::start().await;
    mount(&server, "answerCallbackQuery", json!(true)).await;
    let gateway = gateway(&server);
    let first = gateway.acknowledge(&interaction("cb1")).await;
    // No callback id: nothing to answer.
    let second = gateway.acknowledge(&interaction("")).await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    second.unwrap();
    let posts = bodies(&requests, "answerCallbackQuery");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["callback_query_id"], "cb1");
    assert!(posts[0].get("text").is_none());
}

/// A short plain `respond` is the press's notice; a long one, or one with buttons, is a
/// message to `message.channel` plus an empty answer; with no callback id it only sends.
#[tokio::test]
async fn respond_picks_notice_or_message() {
    let server = MockServer::start().await;
    mount(&server, "answerCallbackQuery", json!(true)).await;
    mount_sent(&server, "sendMessage", 8).await;
    let gateway = gateway(&server);
    let channel = ChannelRef("telegram:42".into());

    let first = gateway
        .respond(&interaction("c1"), Outbound::text(channel.clone(), "Done."))
        .await;
    let second = gateway
        .respond(
            &interaction("c2"),
            Outbound::text(channel.clone(), "x".repeat(201)),
        )
        .await;
    let mut with_buttons = Outbound::text(channel.clone(), "Sure?");
    with_buttons.buttons = buttons(1);
    let third = gateway.respond(&interaction("c3"), with_buttons).await;
    let fourth = gateway
        .respond(&interaction(""), Outbound::text(channel, "hello"))
        .await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    second.unwrap();
    third.unwrap();
    fourth.unwrap();
    let answers = bodies(&requests, "answerCallbackQuery");
    assert_eq!(answers[0]["text"], "Done.");
    assert_eq!(answers[0]["show_alert"], false);
    // The short respond sent no message: the three are the long, the buttoned and
    // the empty-id ones, in order.
    let sent = bodies(&requests, "sendMessage");
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["text"], "x".repeat(201));
    assert_eq!(sent[1]["text"], "Sure?");
    assert_eq!(sent[2]["text"], "hello");
    assert_eq!(answers.len(), 3);
    assert!(answers[1].get("text").is_none() && answers[2].get("text").is_none());
    assert_eq!(answers[2]["callback_query_id"], "c3");
}

/// Empty text edits only the keyboard (and an empty list removes it); text edits the text
/// as HTML with the new keyboard.
#[tokio::test]
async fn edit_picks_the_method_by_the_text() {
    let server = MockServer::start().await;
    mount(&server, "editMessageReplyMarkup", json!(true)).await;
    mount_sent(&server, "editMessageText", 5).await;
    let gateway = gateway(&server);
    let target = MessageRef {
        channel: ChannelRef("telegram:42".into()),
        id: "5".into(),
    };

    let first = gateway
        .edit(
            &target,
            Outbound::text(ChannelRef("telegram:42".into()), ""),
        )
        .await;
    let mut out = card(buttons(1), vec![]);
    out.text = "**new**".to_string();
    let second = gateway.edit(&target, out).await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    second.unwrap();
    let markup = bodies(&requests, "editMessageReplyMarkup");
    assert_eq!(markup[0]["message_id"], 5);
    assert_eq!(markup[0]["reply_markup"], json!({ "inline_keyboard": [] }));
    // The empty edit sent no `editMessageText`: only the second one did.
    let text = bodies(&requests, "editMessageText");
    assert_eq!(text.len(), 1);
    assert_eq!(text[0]["text"], "<b>new</b>");
    assert_eq!(text[0]["parse_mode"], "HTML");
    assert_eq!(layout(&text[0]["reply_markup"]).len(), 1);
}

/// A 400 "message is not modified" is success; another 400 is a refusal.
#[tokio::test]
async fn not_modified_is_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/editMessageReplyMarkup")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "ok": false, "error_code": 400,
            "description": "Bad Request: message is not modified: specified new message content and reply markup are exactly the same"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/editMessageText")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "ok": false, "description": "Bad Request: message to edit not found"
        })))
        .mount(&server)
        .await;
    let gateway = gateway(&server);
    let target = MessageRef {
        channel: ChannelRef("telegram:42".into()),
        id: "5".into(),
    };
    let empty = Outbound::text(ChannelRef("telegram:42".into()), "");
    let first = gateway.edit(&target, empty).await;
    let mut with_text = Outbound::text(ChannelRef("telegram:42".into()), "x");
    with_text.text = "x".into();
    let second_is_err = gateway.edit(&target, with_text).await.is_err();
    // The server is dropped before the result's own unwrap and the assert can
    // panic.
    drop(server);
    first.unwrap();
    assert!(second_is_err);
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Inbound>>);

#[async_trait]
impl InboundHandler for Recorder {
    async fn handle(&self, event: Inbound) {
        self.0.lock().unwrap().push(event);
    }
}

fn press(from: i64, message: Value, data: Option<&str>) -> Value {
    json!({ "update_id": 1, "callback_query": { "id": "cb9", "from": { "id": from }, "message": message, "data": data } })
}

fn card_message() -> Value {
    json!({ "message_id": 77, "date": 1_800_000_000, "chat": { "id": OWNER, "type": "private" } })
}

async fn poll(
    server: &MockServer,
    update: Value,
) -> (Result<usize, letopis_core::error::ChatError>, Vec<Inbound>) {
    ring_provider();
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [update] })),
        )
        .up_to_n_times(1)
        .mount(server)
        .await;
    let recorder = Arc::new(Recorder::default());
    let mut poller =
        TelegramPoller::new(BotApi::new(&server.uri(), TOKEN), OWNER, recorder.clone());
    // The result travels out: each caller unwraps it after its own drop.
    let polled = poller.poll_once().await;
    (polled, recorder.0.lock().unwrap().clone())
}

/// The user's press becomes an `Inbound::Button` with the decoded action, the card's message
/// and a `telegram:<callback id>` interaction whose token is the chat id.
#[tokio::test]
async fn an_owner_press_becomes_a_button_event() {
    let server = MockServer::start().await;
    mount(&server, "answerCallbackQuery", json!(true)).await;
    let action = ButtonAction::Card {
        item: ItemId::new(),
        action: CardAction::Drop,
    };
    let data = action.encode_compact();
    let (polled, events) = poll(&server, press(OWNER, card_message(), Some(&data))).await;
    // The requests are taken and the server dropped before the polled result's
    // unwrap, the let-else's own panic and the asserts can unwind.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    polled.unwrap();
    let [
        Inbound::Button {
            channel,
            message,
            action: got,
            interaction,
        },
    ] = events.as_slice()
    else {
        panic!("one button event: {events:?}");
    };
    assert_eq!(channel.0, "telegram:42");
    assert_eq!(message.channel.0, "telegram:42");
    assert_eq!(message.id, "77");
    assert_eq!(*got, action);
    assert_eq!(interaction.id, "telegram:cb9");
    assert_eq!(interaction.token, "42");
    assert!(
        bodies(&requests, "answerCallbackQuery").is_empty(),
        "the hub answers it"
    );
}

/// A press by someone else is dropped; unreadable data, a missing message and an inaccessible
/// one (date 0) get the "no longer valid" notice and no event.
#[tokio::test]
async fn strangers_and_stale_buttons_are_dropped() {
    let good = ButtonAction::Card {
        item: ItemId::new(),
        action: CardAction::Done,
    }
    .encode_compact();
    let stranger = MockServer::start().await;
    mount(&stranger, "answerCallbackQuery", json!(true)).await;
    let (stranger_polled, stranger_events) =
        poll(&stranger, press(7, card_message(), Some(&good))).await;
    let stranger_requests = stranger.received_requests().await.unwrap();
    // The server is dropped before the polled result's unwrap and the asserts can
    // panic.
    drop(stranger);
    stranger_polled.unwrap();
    let stranger_answers = bodies(&stranger_requests, "answerCallbackQuery");
    assert!(stranger_events.is_empty());
    assert!(stranger_answers.is_empty());

    let stale = [
        press(OWNER, card_message(), Some("nonsense")),
        press(OWNER, card_message(), None),
        press(OWNER, Value::Null, Some(&good)),
        press(
            OWNER,
            json!({ "message_id": 77, "date": 0, "chat": { "id": OWNER, "type": "private" } }),
            Some(&good),
        ),
    ];
    let mut checked = Vec::new();
    for update in stale {
        let server = MockServer::start().await;
        mount(&server, "answerCallbackQuery", json!(true)).await;
        let (polled, events) = poll(&server, update).await;
        let requests = server.received_requests().await.unwrap();
        // The server is dropped before the polled results' unwraps and the
        // asserts can panic.
        drop(server);
        polled.unwrap();
        checked.push((events, bodies(&requests, "answerCallbackQuery")));
    }
    for (events, answers) in checked {
        assert!(events.is_empty());
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["callback_query_id"], "cb9");
        assert_eq!(answers[0]["text"], "That button is no longer valid.");
    }
}

/// The user's press on a card in a group chat is refused with the "no longer valid" answer.
#[tokio::test]
async fn a_press_in_a_group_chat_is_refused() {
    let good = ButtonAction::Card {
        item: ItemId::new(),
        action: CardAction::Done,
    }
    .encode_compact();
    let server = MockServer::start().await;
    mount(&server, "answerCallbackQuery", json!(true)).await;
    let group =
        json!({ "message_id": 77, "date": 1_800_000_000, "chat": { "id": -100, "type": "group" } });
    let (polled, events) = poll(&server, press(OWNER, group, Some(&good))).await;
    let requests = server.received_requests().await.unwrap();
    // The server is dropped before the polled result's unwrap and the asserts can
    // panic.
    drop(server);
    polled.unwrap();
    let answers = bodies(&requests, "answerCallbackQuery");
    assert!(events.is_empty());
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["text"], "That button is no longer valid.");
}

/// When Telegram refuses the notice (the press is too old), a short `respond` falls back to
/// a message so the answer is not lost.
#[tokio::test]
async fn a_refused_notice_falls_back_to_a_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/answerCallbackQuery")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "ok": false, "description": "Bad Request: query is too old and response timeout expired"
        })))
        .mount(&server)
        .await;
    mount_sent(&server, "sendMessage", 8).await;
    let gateway = gateway(&server);
    let sent = gateway
        .respond(
            &interaction("old"),
            Outbound::text(ChannelRef("telegram:42".into()), "Undone."),
        )
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    sent.unwrap();
    let sent = bodies(&requests, "sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["text"], "Undone.");
}

/// Counts the `sendChatAction` calls the mock has seen.
async fn typing_calls(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().ends_with("sendChatAction"))
        .count()
}

/// A handler that ends once the mock has seen `seen` `sendChatAction` calls, so the
/// test never depends on the machine's speed; the test's outer limit fails it. The
/// count rises after the wait loop, so it means "the handler finished": a send that
/// ended the race would drop the handler before this line.
struct WaitUntilSeen {
    server: Arc<MockServer>,
    seen: usize,
    calls: Arc<Mutex<usize>>,
}

#[async_trait]
impl InboundHandler for WaitUntilSeen {
    async fn handle(&self, _event: Inbound) {
        loop {
            if typing_calls(&self.server).await >= self.seen {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        *self.calls.lock().unwrap() += 1;
    }
}

/// A poller for one update, with the typing timing.
async fn poller_for(
    server: &MockServer,
    update: Value,
    handler: Arc<dyn InboundHandler>,
    after: Duration,
    every: Duration,
) -> TelegramPoller {
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [update] })),
        )
        .up_to_n_times(1)
        .mount(server)
        .await;
    TelegramPoller::new(BotApi::new(&server.uri(), TOKEN), OWNER, handler)
        .with_typing_timing(after, every)
}

/// While a slow press is handled, Telegram shows "typing…" (the first ping after
/// `after`, the handler ends once the test saw one); the poller never answers the
/// callback itself — the hub answers it once, with the notice.
#[tokio::test]
async fn a_slow_button_press_shows_typing_and_the_press_is_not_answered_by_the_poller() {
    ring_provider();
    let server = Arc::new(MockServer::start().await);
    mount(&server, "answerCallbackQuery", json!(true)).await;
    let data = ButtonAction::Card {
        item: ItemId::new(),
        action: CardAction::Done,
    }
    .encode_compact();
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: server.clone(),
        seen: 1,
        calls: calls.clone(),
    });
    let mut poller = poller_for(
        &server,
        press(OWNER, card_message(), Some(&data)),
        handler,
        Duration::from_millis(20),
        Duration::from_millis(30),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The counts are taken and the server dropped before the timeout's own
    // unwrap and the asserts can panic.
    let typing = typing_calls(&server).await;
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let answers = bodies(&requests, "answerCallbackQuery");
    result
        .expect("the press ends once a typing call arrived")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(typing >= 1);
    assert!(
        answers.is_empty(),
        "the poller does not answer the press; the hub does"
    );
}

/// A stale press gets its "no longer valid" notice and no typing: it never reaches the
/// handler, and the race is not run for it. The notice answers with a 50 ms delay, so
/// a press raced through the typing helper would necessarily show typing — the zero
/// first delay means the first ping arrives at once, well inside the window.
#[tokio::test]
async fn a_stale_press_shows_no_typing() {
    ring_provider();
    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/answerCallbackQuery")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "result": true }))
                .set_delay(Duration::from_millis(50)),
        )
        .mount(&server)
        .await;
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: server.clone(),
        seen: 1,
        calls: calls.clone(),
    });
    let mut poller = poller_for(
        &server,
        press(OWNER, card_message(), Some("nonsense")),
        handler,
        Duration::ZERO,
        Duration::from_millis(1),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The counts are taken and the server dropped before the timeout's own
    // unwrap and the asserts can panic.
    let typing = typing_calls(&server).await;
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let answers = bodies(&requests, "answerCallbackQuery");
    result.expect("the stale press is answered").unwrap();
    assert_eq!(*calls.lock().unwrap(), 0);
    assert_eq!(typing, 0);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["text"], "That button is no longer valid.");
}
