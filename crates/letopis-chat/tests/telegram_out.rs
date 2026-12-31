//! The Telegram gateway against a mock Bot API: HTML text, splitting, replies, pictures,
//! reactions and the error classes.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_chat::telegram::html;
use letopis_chat::{BotApi, TelegramGateway};
use letopis_core::chat::{AnswerLine, ChannelRef, LineKind, MessageRef, Outbound};
use letopis_core::error::{ChatError, FileError};
use letopis_core::ports::{ChatGateway, FileStore};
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

/// A file store holding a few named blobs.
struct Files(HashMap<String, Vec<u8>>);

#[async_trait]
impl FileStore for Files {
    async fn put(
        &self,
        _bytes: &[u8],
        _mime: &str,
        _name: Option<&str>,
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

async fn gateway(server: &MockServer) -> TelegramGateway {
    ring_provider();
    let files = Files(HashMap::from([("abc".to_string(), vec![1, 2, 3])]));
    TelegramGateway::new(BotApi::new(&server.uri(), TOKEN), OWNER, Arc::new(files))
}

/// Answers `method_name` with a sent message id `id`.
async fn mount_ok(server: &MockServer, method_name: &str, id: i64) {
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/{method_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "ok": true, "result": { "message_id": id, "date": 0, "chat": { "id": OWNER, "type": "private" } } }),
        ))
        .mount(server)
        .await;
}

fn bodies(requests: &[wiremock::Request], method_name: &str) -> Vec<Value> {
    requests
        .iter()
        .filter(|r| r.url.path().ends_with(method_name))
        .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
        .collect()
}

fn to(channel: &str, text: &str) -> Outbound {
    Outbound::text(ChannelRef(channel.to_string()), text)
}

/// Bold, quotes and small lines become tags; `<`, `&` are escaped; an escaped `\*` is a plain `*`.
#[test]
fn engine_markdown_becomes_telegram_html() {
    assert_eq!(html::convert("**x** y"), "<b>x</b> y");
    assert_eq!(
        html::convert("> q1\n> q2\nafter"),
        "<blockquote>q1\nq2</blockquote>\nafter"
    );
    assert_eq!(html::convert("a < b & c > d"), "a &lt; b &amp; c &gt; d");
    assert_eq!(html::convert("\\*not bold\\*"), "*not bold*");
    assert_eq!(html::convert("**a \\*\\* b**"), "<b>a ** b</b>");
    assert_eq!(html::convert("-# small"), "<i>small</i>");
    assert_eq!(
        html::convert("**open"),
        "**open",
        "an unclosed bold stays literal"
    );
    assert_eq!(
        html::convert("_i_ `c` [l](http://x)"),
        "_i_ `c` [l](http://x)"
    );
}

/// A 9000-character text goes out as 3 messages split on lines, each under the limit.
#[tokio::test]
async fn a_long_text_is_split_into_three_messages() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendMessage", 7).await;
    let gateway = gateway(&server).await;
    let line = "y".repeat(99) + "\n";
    let text = line.repeat(90); // 9000 chars
    let sent = gateway.send(to("telegram:42", &text)).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let sent = sent.unwrap();
    let posts = bodies(&requests, "sendMessage");
    assert_eq!(posts.len(), 3);
    for post in &posts {
        assert!(post["text"].as_str().unwrap().chars().count() <= 4096);
        assert_eq!(post["parse_mode"], "HTML");
    }
    assert_eq!(sent.channel.0, "telegram:42");
    assert_eq!(sent.id, "7");
}

/// `reply_to` sets `reply_parameters` on the first message; `telegram:owner` posts to the
/// owner's id and the returned ref holds the resolved chat.
#[tokio::test]
async fn reply_threads_and_owner_resolves() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendMessage", 11).await;
    let gateway = gateway(&server).await;
    let mut out = to("telegram:owner", "**hi**");
    out.reply_to = Some(MessageRef {
        channel: ChannelRef("telegram:42".to_string()),
        id: "5".to_string(),
    });
    let sent = gateway.send(out).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let sent = sent.unwrap();
    let posts = bodies(&requests, "sendMessage");
    assert_eq!(posts[0]["chat_id"], OWNER);
    assert_eq!(posts[0]["text"], "<b>hi</b>");
    assert_eq!(posts[0]["reply_parameters"]["message_id"], 5);
    assert_eq!(
        sent.channel.0, "telegram:42",
        "the resolved chat, not telegram:owner"
    );
}

/// Answer lines render like Discord's: estimates as guesses, ideas with 💡.
#[tokio::test]
async fn answer_lines_are_rendered() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendMessage", 1).await;
    let gateway = gateway(&server).await;
    let mut out = to("telegram:42", "ignored");
    out.lines = vec![
        AnswerLine {
            kind: LineKind::Estimate,
            text: "15".to_string(),
        },
        AnswerLine {
            kind: LineKind::Idea,
            text: "try".to_string(),
        },
    ];
    let sent = gateway.send(out).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the assert can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    sent.unwrap();
    assert_eq!(
        bodies(&requests, "sendMessage")[0]["text"],
        "~15 (guess)\n💡 try"
    );
}

/// The picture goes after the text; when it fails the text is still sent and the send is ok.
#[tokio::test]
async fn the_photo_follows_the_text_and_may_fail() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendMessage", 3).await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendPhoto")))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({ "ok": false, "description": "bad" })),
        )
        .mount(&server)
        .await;
    let gateway = gateway(&server).await;
    let mut out = to("telegram:42", "look");
    out.images = vec!["abc".to_string(), "missing".to_string()];
    let sent = gateway.send(out).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let sent = sent.unwrap();
    assert_eq!(sent.id, "3", "the text's ref");
    let order: Vec<&str> = requests
        .iter()
        .map(|r| r.url.path().rsplit('/').next().unwrap())
        .collect();
    assert_eq!(
        order,
        ["sendMessage", "sendPhoto"],
        "text first; the missing image sends nothing"
    );
}

/// A photo-only message that is accepted returns the photo's message.
#[tokio::test]
async fn a_photo_only_message_is_sent() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendPhoto", 9).await;
    let gateway = gateway(&server).await;
    let mut out = to("telegram:42", "");
    out.images = vec!["abc".to_string()];
    let sent = gateway.send(out).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the assert can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    assert_eq!(sent.unwrap().id, "9");
    let request = &requests[0];
    assert!(String::from_utf8_lossy(&request.body).contains("name=\"photo\""));
}

/// ✅ reacts 👌, ⚠️ 😢; an unknown emoji sends nothing; unreact clears the list.
#[tokio::test]
async fn reactions_map_filter_and_clear() {
    let server = MockServer::start().await;
    mount_ok(&server, "setMessageReaction", 0).await;
    let gateway = gateway(&server).await;
    let target = MessageRef {
        channel: ChannelRef("telegram:42".to_string()),
        id: "8".to_string(),
    };
    let results = vec![
        gateway.react(&target, "✅").await,
        gateway.react(&target, "⚠️").await,
        gateway.react(&target, "👀").await,
        gateway.react(&target, "🧿").await,
        gateway.unreact(&target, "👀").await,
    ];
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    for result in results {
        result.unwrap();
    }
    let posts = bodies(&requests, "setMessageReaction");
    assert_eq!(posts.len(), 4, "the unknown emoji sent no request");
    assert_eq!(
        posts[0]["reaction"],
        json!([{ "type": "emoji", "emoji": "👌" }])
    );
    assert_eq!(posts[1]["reaction"][0]["emoji"], "😢");
    assert_eq!(posts[2]["reaction"][0]["emoji"], "👀");
    assert_eq!(posts[3]["reaction"], json!([]));
    assert_eq!(posts[0]["message_id"], 8);
}

/// 4xx other than 429 is a refusal; 429 and 5xx are temporary; so is no connection. Unsupported
/// calls are refused, and nothing carries the token.
#[tokio::test]
async fn errors_are_classified() {
    let server = MockServer::start().await;
    let gateway = gateway(&server).await;
    let mut classified = Vec::new();
    for (status, refused) in [(400, true), (403, true), (429, false), (500, false)] {
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({ "ok": false, "description": "no" })),
            )
            .mount(&server)
            .await;
        classified.push((status, refused, gateway.send(to("telegram:42", "x")).await));
    }
    let dead = TelegramGateway::new(
        BotApi::new("http://127.0.0.1:1", TOKEN),
        OWNER,
        Arc::new(Files(HashMap::new())),
    );
    let dead_result = dead.send(to("telegram:42", "x")).await;
    let target = MessageRef {
        channel: ChannelRef("telegram:42".to_string()),
        id: "1".to_string(),
    };
    let edit_is_err = gateway.edit(&target, to("telegram:42", "x")).await.is_err();
    let discord_is_err = gateway.send(to("discord:1", "x")).await.is_err();
    let empty_is_err = gateway.send(to("telegram:42", "")).await.is_err();
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let dead_err = dead_result.unwrap_err();
    for (status, refused, result) in classified {
        let err = result.unwrap_err();
        assert_eq!(
            matches!(err, ChatError::Refused(_)),
            refused,
            "{status}: {err:?}"
        );
        assert!(!format!("{err:?}").contains("SECRET-TOKEN"));
    }
    assert!(matches!(dead_err, ChatError::Temporary(_)), "{dead_err:?}");
    assert!(!format!("{dead_err:?}").contains("SECRET-TOKEN"));
    assert!(edit_is_err, "an edit the server refuses is an error");
    assert!(discord_is_err);
    assert!(empty_is_err, "empty is refused");
}

/// An emoji-heavy text is split by UTF-16 units: no message is over 4096 units.
#[tokio::test]
async fn an_emoji_text_is_split_by_utf16_units() {
    let server = MockServer::start().await;
    mount_ok(&server, "sendMessage", 7).await;
    let gateway = gateway(&server).await;
    let text = "\u{1F600}".repeat(3000);
    let sent = gateway.send(to("telegram:42", &text)).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    sent.unwrap();
    let posts = bodies(&requests, "sendMessage");
    assert_eq!(posts.len(), 2);
    for post in &posts {
        assert!(post["text"].as_str().unwrap().encode_utf16().count() <= 4096);
    }
}

/// Part 2 failing after part 1 went out is not an error (the caller would send everything
/// again): the send returns part 1's ref.
#[tokio::test]
async fn a_failed_later_part_keeps_the_first_parts_ref() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok": true, "result": { "message_id": 11, "date": 0, "chat": { "id": OWNER, "type": "private" } }
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(2)
        .mount(&server)
        .await;
    let gateway = gateway(&server).await;
    let text = ("z".repeat(99) + "\n").repeat(90);
    let sent = gateway.send(to("telegram:42", &text)).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let sent = sent.unwrap();
    assert_eq!(sent.id, "11");
    assert_eq!(
        bodies(&requests, "sendMessage").len(),
        2,
        "stopped at the failure"
    );
}

/// A send whose first part fails is an error (nothing went out).
#[tokio::test]
async fn a_failed_first_part_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let gateway = gateway(&server).await;
    let text = ("z".repeat(99) + "\n").repeat(90);
    let is_err = gateway.send(to("telegram:42", &text)).await.is_err();
    // The requests are taken and the server dropped before the assert can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    assert!(is_err);
    assert_eq!(bodies(&requests, "sendMessage").len(), 1);
}
