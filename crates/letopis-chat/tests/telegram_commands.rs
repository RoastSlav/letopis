//! Telegram commands against a mock Bot API: parsed from `slash_commands()`, answered through
//! `telegram:` interactions, registered with `setMyCommands`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use letopis_chat::commands::slash_commands;
use letopis_chat::{BotApi, TelegramChat, TelegramPoller};
use letopis_core::chat::{Command, Inbound};
use letopis_core::ports::InboundHandler;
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

#[derive(Default)]
struct Recorder(Mutex<Vec<Inbound>>);

#[async_trait]
impl InboundHandler for Recorder {
    async fn handle(&self, event: Inbound) {
        self.0.lock().unwrap().push(event);
    }
}

fn bodies(requests: &[wiremock::Request], method_name: &str) -> Vec<Value> {
    requests
        .iter()
        .filter(|r| r.url.path().ends_with(method_name))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

/// Sends `text` as the user's message; the server is dropped inside, so the
/// returned requests are all there is to assert on.
async fn say(text: &str) -> (Vec<Inbound>, Vec<wiremock::Request>) {
    ring_provider();
    let server = MockServer::start().await;
    let update = json!({ "update_id": 1, "message": {
        "message_id": 9, "date": 1_800_000_000, "from": { "id": OWNER },
        "chat": { "id": OWNER, "type": "private" }, "text": text } });
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [update] })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": {} })))
        .mount(&server)
        .await;
    let recorder = Arc::new(Recorder::default());
    let mut poller =
        TelegramPoller::new(BotApi::new(&server.uri(), TOKEN), OWNER, recorder.clone());
    let polled = poller.poll_once().await;
    let requests = server.received_requests().await.unwrap();
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    polled.unwrap();
    (recorder.0.lock().unwrap().clone(), requests)
}

/// The one command that arrived, with its interaction.
fn command_of(events: &[Inbound]) -> Command {
    let [
        Inbound::Command {
            channel,
            command,
            interaction,
        },
    ] = events
    else {
        panic!("one command: {events:?}");
    };
    assert_eq!(channel.0, "telegram:42");
    assert_eq!(interaction.id, "telegram:");
    assert_eq!(interaction.token, "42");
    command.clone()
}

fn opts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
        .collect()
}

#[tokio::test]
async fn commands_become_inbound_commands() {
    let (events, _) = say("/status").await;
    let c = command_of(&events);
    assert_eq!((c.name.as_str(), c.options), ("status", vec![]));
    let (events, _) = say("/forget 2").await;
    assert_eq!(command_of(&events).options, opts(&[("n", "2")]));
    let (events, _) = say("/settings set schedule.morning 07:00").await;
    assert_eq!(
        command_of(&events).options,
        opts(&[("set", ""), ("key", "schedule.morning"), ("value", "07:00")])
    );
    // The last text parameter takes the rest of the line.
    let (events, _) = say(r#"/settings set roles.chat ["codex", "x"]"#).await;
    assert_eq!(
        command_of(&events).options,
        opts(&[
            ("set", ""),
            ("key", "roles.chat"),
            ("value", r#"["codex", "x"]"#)
        ])
    );
    let (events, _) = say("/tests remove 3").await;
    assert_eq!(
        command_of(&events).options,
        opts(&[("remove", ""), ("n", "3")])
    );
    let (events, _) = say("/page").await;
    assert!(command_of(&events).options.is_empty());
}

/// `/sensitivity` parses with its optional `n` and `level`: bare it
/// lists, `2 normal` reaches the engine as `n` + `level`.
#[tokio::test]
async fn sensitivity_with_number_and_level_parses() {
    let (events, _) = say("/sensitivity").await;
    let c = command_of(&events);
    assert_eq!((c.name.as_str(), c.options), ("sensitivity", vec![]));
    let (events, _) = say("/sensitivity 2 normal").await;
    assert_eq!(
        command_of(&events).options,
        opts(&[("n", "2"), ("level", "normal")])
    );
}

#[tokio::test]
async fn a_bot_suffix_and_booleans_are_accepted() {
    let (events, _) = say("/status@letopis_bot").await;
    assert_eq!(command_of(&events).name, "status");
    let (events, _) = say("/trust codex yes").await;
    assert_eq!(
        command_of(&events).options,
        opts(&[("provider", "codex"), ("confirm", "true")])
    );
    let (events, _) = say("/trust codex false").await;
    assert_eq!(
        command_of(&events).options,
        opts(&[("provider", "codex"), ("confirm", "false")])
    );
}

#[tokio::test]
async fn bad_words_get_the_usage_reply_and_no_command() {
    for (text, usage) in [
        ("/settings set", "Usage: /settings set <key> <value>"),
        (
            "/settings set schedule.morning",
            "Usage: /settings set <key> <value>",
        ),
        ("/forget two", "Usage: /forget <n>"),
        ("/trust codex maybe", "Usage: /trust <provider> <confirm>"),
        (
            "/settings nope",
            "Usage: /settings <show|set|history|undo|apply>",
        ),
    ] {
        let (events, requests) = say(text).await;
        assert!(events.is_empty(), "{text}");
        let sent = bodies(&requests, "sendMessage");
        assert_eq!(sent.len(), 1, "{text}");
        assert_eq!(sent[0]["text"], usage);
    }
}

#[tokio::test]
async fn an_unknown_slash_is_a_message_and_start_says_hello() {
    let (events, _) = say("/etc/hosts has the entry").await;
    let [Inbound::Message { text, .. }] = events.as_slice() else {
        panic!("a message: {events:?}");
    };
    assert_eq!(text, "/etc/hosts has the entry");
    let (events, requests) = say("/start").await;
    assert!(events.is_empty());
    assert_eq!(bodies(&requests, "sendMessage").len(), 1);
}

/// A command with a leading space is a command: the check and the parse
/// see the trimmed text. A text that is not a command is filed as sent, leading
/// space and all.
#[tokio::test]
async fn a_command_with_leading_space_is_a_command() {
    let (events, _) = say("  /status").await;
    assert_eq!(command_of(&events).name, "status");
    let (events, _) = say(" /forget 2").await;
    assert_eq!(command_of(&events).options, opts(&[("n", "2")]));
    let (events, _) = say("  /etc/hosts has the entry").await;
    let [Inbound::Message { text, .. }] = events.as_slice() else {
        panic!("a message: {events:?}");
    };
    assert_eq!(text, "  /etc/hosts has the entry");
}

/// The channels doc names the `/sensitivity` command: the docs cannot
/// drift from what the bot answers.
#[test]
fn the_docs_name_the_sensitivity_command() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join("docs/channels.md"))
        .unwrap_or_else(|err| panic!("reading docs/channels.md: {err}"));
    assert!(
        text.contains("/sensitivity"),
        "docs/channels.md names /sensitivity"
    );
}

/// `setMyCommands` carries every command of `slash_commands()` with its description, in one
/// call.
#[tokio::test]
async fn the_menu_is_registered_from_the_slash_table() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/setMyCommands")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": true })),
        )
        .mount(&server)
        .await;
    let result = TelegramChat::new(BotApi::new(&server.uri(), TOKEN))
        .register_commands()
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();
    let calls = bodies(&requests, "setMyCommands");
    assert_eq!(calls.len(), 1);
    let sent: Vec<(String, String)> = calls[0]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["command"].as_str().unwrap().to_string(),
                c["description"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let table: Vec<(String, String)> = slash_commands()
        .iter()
        .map(|c| (c.name.clone(), c.description.clone()))
        .collect();
    assert_eq!(sent, table);
    assert!(sent.len() >= 12);
}

/// a menu registration that fails is logged by `register_menu` and
/// not fatal; `register_commands` still answers the error, and both calls reached
/// the API.
#[tokio::test]
async fn a_failed_menu_registration_is_not_fatal() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/setMyCommands")))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({ "ok": false, "description": "Bad Request" })),
        )
        .mount(&server)
        .await;
    let chat = TelegramChat::new(BotApi::new(&server.uri(), TOKEN));
    let first_is_err = chat.register_commands().await.is_err();
    chat.register_menu().await;
    // The requests are taken and the server dropped before the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    assert!(first_is_err);
    assert_eq!(bodies(&requests, "setMyCommands").len(), 2);
}

/// `send_typing` posts `sendChatAction` with the chat id and the `typing` action.
#[tokio::test]
async fn send_typing_posts_the_chat_action() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendChatAction")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": true })),
        )
        .mount(&server)
        .await;
    let result = BotApi::new(&server.uri(), TOKEN).send_typing(OWNER).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();
    let calls = bodies(&requests, "sendChatAction");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["chat_id"], OWNER);
    assert_eq!(calls[0]["action"], "typing");
}

/// A failed `send_typing` is logged by its kind: the error text (what the poller's debug
/// line holds) names the method and never the URL, which carries the token — a refused
/// answer and a transport error alike.
#[tokio::test]
async fn a_failed_send_typing_error_holds_no_token() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendChatAction")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let result = BotApi::new(&server.uri(), TOKEN).send_typing(OWNER).await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("sendChatAction"), "{error}");
    assert!(!error.contains(TOKEN), "{error}");

    // Transport: nothing listens on the port, so the error would carry the URL —
    // and with it the token — without `without_url()`.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = BotApi::new(&format!("http://127.0.0.1:{port}"), TOKEN)
        .send_typing(OWNER)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("sendChatAction"), "{error}");
    assert!(!error.contains(TOKEN), "{error}");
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
    /// Extra time the handler stays pending after it has seen its calls, so the test
    /// can watch what the ping loop does next.
    linger: Duration,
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
        tokio::time::sleep(self.linger).await;
        *self.calls.lock().unwrap() += 1;
    }
}

/// A handler that stays pending for `pending`, records the event, and counts itself
/// once when it ends, so the count means "the handler finished".
struct PendingFor {
    pending: Duration,
    calls: Arc<Mutex<usize>>,
    events: Arc<Mutex<Vec<Inbound>>>,
}

#[async_trait]
impl InboundHandler for PendingFor {
    async fn handle(&self, event: Inbound) {
        self.events.lock().unwrap().push(event);
        tokio::time::sleep(self.pending).await;
        *self.calls.lock().unwrap() += 1;
    }
}

/// The user's message with `text`, as an update.
fn text_update(text: &str) -> Value {
    json!({ "update_id": 1, "message": {
        "message_id": 9, "date": 1_800_000_000, "from": { "id": OWNER },
        "chat": { "id": OWNER, "type": "private" }, "text": text } })
}

/// A poller for one update of `text`, with the typing timing.
async fn poller_with(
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

/// While a slow command runs, Telegram shows "typing…": the first ping after `after`,
/// then every `every`, until the handler ends. The handler ends when the test has seen
/// two pings (never a fixed sleep). After the return the pings stop: at most one more
/// may have been on the wire.
#[tokio::test]
async fn a_slow_command_shows_typing_until_it_answers() {
    ring_provider();
    let server = Arc::new(MockServer::start().await);
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: server.clone(),
        seen: 2,
        linger: Duration::ZERO,
        calls: calls.clone(),
    });
    let mut poller = poller_with(
        &server,
        text_update("/status"),
        handler,
        Duration::from_millis(20),
        Duration::from_millis(30),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    let at_return = typing_calls(&server).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let later = typing_calls(&server).await;
    // The server is dropped before the timeout's own unwrap and the asserts can
    // panic.
    drop(server);
    result
        .expect("the command ends once two typing calls arrived")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(at_return >= 2, "typing while the command ran: {at_return}");
    assert!(
        later <= at_return + 1,
        "typing stops when the handler ends: {at_return} then {later}"
    );
}

/// A fast command shows nothing: the first ping waits half a second, and the handler
/// ends before it.
#[tokio::test]
async fn a_fast_command_shows_no_typing() {
    ring_provider();
    let server = MockServer::start().await;
    let recorder = Arc::new(Recorder::default());
    let mut poller = poller_with(
        &server,
        text_update("/status"),
        recorder.clone(),
        Duration::from_millis(500),
        Duration::from_secs(4),
    )
    .await;
    let result = poller.poll_once().await;
    // The count is taken and the server dropped before the result's own unwrap
    // and the asserts can panic.
    let typing = typing_calls(&server).await;
    drop(server);
    result.unwrap();
    assert_eq!(typing, 0);
    assert_eq!(recorder.0.lock().unwrap().len(), 1);
}

/// The first delay holds the first ping: with an hour to wait, a handler that stays
/// pending 200 ms sees no `sendChatAction` at all — the first ping waits `after`,
/// however long the handler runs.
#[tokio::test]
async fn no_ping_before_the_first_delay() {
    ring_provider();
    let server = MockServer::start().await;
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(PendingFor {
        pending: Duration::from_millis(200),
        calls: calls.clone(),
        events: Arc::new(Mutex::new(Vec::new())),
    });
    let mut poller = poller_with(
        &server,
        text_update("/status"),
        handler,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The count is taken and the server dropped before the timeout's own unwrap
    // and the asserts can panic.
    let typing = typing_calls(&server).await;
    drop(server);
    result.expect("the handler ends on its own").unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(typing, 0);
}

/// The interval holds the next ping: with an hour between pings, a handler that has
/// seen the first call and then stays pending 100 ms sees exactly one — the loop
/// waits `every` before the next ping, however long the handler lingers.
#[tokio::test]
async fn the_interval_holds_the_next_ping() {
    ring_provider();
    let server = Arc::new(MockServer::start().await);
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: server.clone(),
        seen: 1,
        linger: Duration::from_millis(100),
        calls: calls.clone(),
    });
    let mut poller = poller_with(
        &server,
        text_update("/status"),
        handler,
        Duration::from_millis(20),
        Duration::from_secs(3600),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The count is taken and the server dropped before the timeout's own unwrap
    // and the asserts can panic.
    let typing = typing_calls(&server).await;
    drop(server);
    result
        .expect("the handler ends once the first ping arrived and it lingered")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(typing, 1);
}

/// A hanging or failing `sendChatAction` never delays the command: the handler is
/// polled first and ends the race, the hung send is dropped when it returns, the
/// failed one is logged and the ping goes on. The hanging case's handler ends when
/// the first request arrived, the failing case's only once it has seen two pings (the
/// ping went on after the failure); the outer limit fails the test if the command
/// waits for a send.
#[tokio::test]
async fn a_failing_or_hanging_typing_call_does_not_delay_the_command() {
    // Hanging: the answer never arrives while the test runs.
    ring_provider();
    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendChatAction")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "result": true }))
                .set_delay(Duration::from_secs(60)),
        )
        .mount(&server)
        .await;
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: server.clone(),
        seen: 1,
        linger: Duration::ZERO,
        calls: calls.clone(),
    });
    let mut poller = poller_with(
        &server,
        text_update("/status"),
        handler,
        Duration::from_millis(20),
        Duration::from_millis(30),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The count is taken and the server dropped before the timeout's own unwrap
    // and the asserts can panic.
    let typing = typing_calls(&server).await;
    drop(server);
    result
        .expect("a hung typing call does not delay the command")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(typing >= 1);

    // Failing: every send answers 500; the ping goes on after the failure and the
    // handler still ends — it ends only once it has seen two pings.
    let failing = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendChatAction")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&failing)
        .await;
    let calls = Arc::new(Mutex::new(0));
    let handler = Arc::new(WaitUntilSeen {
        server: failing.clone(),
        seen: 2,
        linger: Duration::ZERO,
        calls: calls.clone(),
    });
    let mut poller = poller_with(
        &failing,
        text_update("/status"),
        handler,
        Duration::from_millis(20),
        Duration::from_millis(30),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The count is taken and the server dropped before the timeout's own unwrap
    // and the asserts can panic.
    let typing = typing_calls(&failing).await;
    drop(failing);
    result
        .expect("a failing typing call does not delay the command")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert!(typing >= 2);
}

/// An ordinary message gets no typing: the race is only for commands and button
/// presses. The handler stays pending 200 ms — with a 20 ms first delay, a message
/// run through the typing helper would show typing; it must not.
#[tokio::test]
async fn an_ordinary_message_shows_no_typing() {
    ring_provider();
    let server = MockServer::start().await;
    let calls = Arc::new(Mutex::new(0));
    let events = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(PendingFor {
        pending: Duration::from_millis(200),
        calls: calls.clone(),
        events: events.clone(),
    });
    let mut poller = poller_with(
        &server,
        text_update("note this down"),
        handler,
        Duration::from_millis(20),
        Duration::from_millis(30),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), poller.poll_once()).await;
    // The counts are taken and the server dropped before the timeout's own
    // unwrap and the asserts can panic.
    let typing = typing_calls(&server).await;
    drop(server);
    let events = events.lock().unwrap().clone();
    result
        .expect("the message is filed while the handler is pending")
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), 1);
    assert_eq!(typing, 0);
    assert!(matches!(events.as_slice(), [Inbound::Message { .. }]));
}
