//! The Telegram client and poller against a mock Bot API: owner-only inbound, files, the
//! offset, and that the token never shows in an error.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use letopis_chat::telegram::Backoff;
use letopis_chat::{BotApi, TelegramPoller};
use letopis_core::chat::Inbound;
use letopis_core::ports::InboundHandler;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "123456:SECRET-TOKEN";
const OWNER: i64 = 42;

/// rustls needs a crypto provider; installing one is the binary's job, so tests install it.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Records what the poller hands over.
#[derive(Default)]
struct Recorder(Mutex<Vec<Inbound>>);

#[async_trait]
impl InboundHandler for Recorder {
    async fn handle(&self, event: Inbound) {
        self.0.lock().unwrap().push(event);
    }
}

impl Recorder {
    fn events(&self) -> Vec<Inbound> {
        self.0.lock().unwrap().clone()
    }
}

fn poller(server: &MockServer) -> (TelegramPoller, Arc<Recorder>) {
    ring_provider();
    let recorder = Arc::new(Recorder::default());
    let poller = TelegramPoller::new(BotApi::new(&server.uri(), TOKEN), OWNER, recorder.clone());
    (poller, recorder)
}

/// A `getUpdates` answer holding `messages` as updates 1, 2, ….
fn updates(messages: Vec<Value>) -> ResponseTemplate {
    let result: Vec<Value> = messages
        .into_iter()
        .enumerate()
        .map(|(i, message)| json!({ "update_id": i + 1, "message": message }))
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": result }))
}

/// A message skeleton from `from` in a chat of `kind`, with `extra` fields merged in.
fn message(from: i64, kind: &str, extra: Value) -> Value {
    let mut base = json!({
        "message_id": 9,
        "date": 1_800_000_000,
        "from": { "id": from },
        "chat": { "id": from, "type": kind },
    });
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    base
}

async fn mount_updates(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(response)
        .up_to_n_times(1)
        .mount(server)
        .await;
}

fn bodies(requests: &[wiremock::Request], method_name: &str) -> Vec<Value> {
    requests
        .iter()
        .filter(|r| r.url.path().ends_with(method_name))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

/// The user's text message becomes an inbound message on `telegram:<chat>`.
#[tokio::test]
async fn an_owner_text_message_becomes_an_inbound_message() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![message(
            OWNER,
            "private",
            json!({ "text": "buy milk" }),
        )]),
    )
    .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The server is dropped before the result's own unwrap, the let-else's
    // panic and the asserts can unwind.
    drop(server);
    assert_eq!(polled.unwrap(), 1);
    let events = recorder.events();
    let [
        Inbound::Message {
            channel,
            message,
            text,
            files,
            at,
        },
    ] = events.as_slice()
    else {
        panic!("one message: {events:?}");
    };
    assert_eq!(channel.0, "telegram:42");
    assert_eq!(message.channel.0, "telegram:42");
    assert_eq!(message.id, "9");
    assert_eq!(text, "buy milk");
    assert!(files.is_empty());
    assert_eq!(at.as_second(), 1_800_000_000);
}

/// Another user, a group and a message with nothing to read are dropped; a stranger's
/// `/status` and the user's group `/status` are dropped before command parsing runs,
/// so no event and no `sendMessage` either. The `/start`s answer by
/// themselves, so the `sendMessage` assertion catches a greeting that runs before
/// the user/private check.
#[tokio::test]
async fn strangers_and_groups_are_dropped() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![
            message(7, "private", json!({ "text": "hi" })),
            message(OWNER, "group", json!({ "text": "hi" })),
            message(OWNER, "private", json!({ "sticker": {} })),
            message(7, "private", json!({ "text": "/status" })),
            message(OWNER, "group", json!({ "text": "/status" })),
            message(7, "private", json!({ "text": "/start" })),
            message(OWNER, "group", json!({ "text": "/start" })),
        ]),
    )
    .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    assert_eq!(polled.unwrap(), 7);
    assert!(recorder.events().is_empty());
    assert!(bodies(&requests, "sendMessage").is_empty());
}

/// A voice update downloads its file through `getFile` and the file URL, with the flag and the
/// duration.
#[tokio::test]
async fn a_voice_note_is_downloaded() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![message(
            OWNER,
            "private",
            json!({ "voice": { "file_id": "V1", "duration": 7.0, "file_size": 5 } }),
        )]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getFile")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "ok": true, "result": { "file_id": "V1", "file_path": "voice/a.oga" } }),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/voice/a.oga")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"OGGDATA".to_vec()))
        .mount(&server)
        .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The requests are taken and the server dropped before the result's own
    // unwrap, the let-else's panic and the asserts can unwind.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    polled.unwrap();
    let events = recorder.events();
    let [Inbound::Message { files, .. }] = events.as_slice() else {
        panic!("one message: {events:?}");
    };
    assert_eq!(files.len(), 1);
    assert!(files[0].voice);
    assert_eq!(files[0].duration_secs, Some(7.0));
    assert_eq!(files[0].bytes, b"OGGDATA");
    assert_eq!(files[0].mime, "audio/ogg");
    assert_eq!(
        bodies(&requests, "getFile"),
        vec![json!({ "file_id": "V1" })]
    );
}

/// The largest photo size is the one downloaded, as `photo.jpg`; the caption becomes the text.
#[tokio::test]
async fn the_largest_photo_is_chosen_and_the_caption_is_the_text() {
    let server = MockServer::start().await;
    let photo = json!([
        { "file_id": "S", "width": 90, "height": 60 },
        { "file_id": "L", "width": 1280, "height": 960 },
        { "file_id": "M", "width": 320, "height": 240 },
    ]);
    mount_updates(
        &server,
        updates(vec![message(
            OWNER,
            "private",
            json!({ "photo": photo, "caption": "the receipt" }),
        )]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getFile")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "result": { "file_path": "photos/l.jpg" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/photos/l.jpg")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"JPEG".to_vec()))
        .mount(&server)
        .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The requests are taken and the server dropped before the result's own
    // unwrap, the let-else's panic and the asserts can unwind.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    polled.unwrap();
    let events = recorder.events();
    let [Inbound::Message { text, files, .. }] = events.as_slice() else {
        panic!("one message: {events:?}");
    };
    assert_eq!(text, "the receipt");
    assert_eq!(files[0].mime, "image/jpeg");
    assert_eq!(files[0].name.as_deref(), Some("photo.jpg"));
    assert!(!files[0].voice);
    assert_eq!(
        bodies(&requests, "getFile"),
        vec![json!({ "file_id": "L" })]
    );
}

/// A document without a name or type falls back to `file` and octet-stream; one over 20 MB
/// gets a refusal message and no `getFile`.
#[tokio::test]
async fn documents_fall_back_and_oversize_files_are_refused() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![
            message(
                OWNER,
                "private",
                json!({ "document": { "file_id": "D", "file_size": 3 } }),
            ),
            message(
                OWNER,
                "private",
                json!({ "document": { "file_id": "BIG", "file_size": 21 * 1024 * 1024 } }),
            ),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getFile")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "ok": true, "result": { "file_path": "docs/d.bin" } })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/docs/d.bin")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"abc".to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": {} })))
        .mount(&server)
        .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The requests are taken and the server dropped before the result's own
    // unwrap, the let-else's panic and the asserts can unwind.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    polled.unwrap();
    let events = recorder.events();
    assert_eq!(events.len(), 1, "the oversize one has nothing left to file");
    let Inbound::Message { files, .. } = &events[0] else {
        panic!("a message");
    };
    assert_eq!(files[0].name.as_deref(), Some("file"));
    assert_eq!(files[0].mime, "application/octet-stream");
    assert_eq!(
        bodies(&requests, "getFile"),
        vec![json!({ "file_id": "D" })]
    );
    let sent = bodies(&requests, "sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], OWNER);
}

/// The next poll asks for the last update id + 1, and a failed poll does not move the offset.
#[tokio::test]
async fn the_offset_follows_handled_updates_and_a_failed_poll_keeps_it() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![
            message(OWNER, "private", json!({ "text": "one" })),
            message(OWNER, "private", json!({ "text": "two" })),
        ]),
    )
    .await;
    mount_updates(&server, ResponseTemplate::new(500)).await;
    mount_updates(
        &server,
        ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [] })),
    )
    .await;
    let (mut poller, _recorder) = poller(&server);
    let first = poller.poll_once().await;
    let second = poller.poll_once().await;
    let third = poller.poll_once().await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    assert!(second.is_err());
    third.unwrap();
    let sent = bodies(&requests, "getUpdates");
    assert_eq!(sent.len(), 3);
    assert!(sent[0].get("offset").is_none());
    assert_eq!(sent[0]["timeout"], 30);
    assert_eq!(
        sent[0]["allowed_updates"],
        json!(["message", "callback_query"])
    );
    assert_eq!(sent[1]["offset"], 3);
    assert_eq!(sent[2]["offset"], 3);
}

/// The backoff doubles from 1 s and stops at 60 s.
#[test]
fn the_backoff_doubles_to_a_cap() {
    let backoff = Backoff::default();
    let mut delay = backoff.first;
    let mut seen = vec![delay.as_secs()];
    for _ in 0..8 {
        delay = backoff.next(delay);
        seen.push(delay.as_secs());
    }
    assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
}

/// `run` keeps polling after failures and stops on shutdown.
#[tokio::test]
async fn run_retries_after_a_failure_and_stops_on_shutdown() {
    let server = MockServer::start().await;
    mount_updates(&server, ResponseTemplate::new(500)).await;
    mount_updates(
        &server,
        updates(vec![message(OWNER, "private", json!({ "text": "again" }))]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [] })))
        .mount(&server)
        .await;
    let (poller, recorder) = poller(&server);
    let poller = poller.with_backoff(Backoff {
        first: Duration::from_millis(5),
        max: Duration::from_millis(20),
    });
    let seen = recorder.clone();
    poller
        .run(async move {
            for _ in 0..200 {
                if !seen.events().is_empty() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    // The server is dropped before the assert can panic.
    let events = recorder.events();
    drop(server);
    assert_eq!(events.len(), 1);
}

/// No error text, `Display` or `Debug`, holds the token: not for a failing `getUpdates`,
/// `getFile` or file download, nor for a connection that cannot be made.
#[tokio::test]
async fn errors_never_contain_the_token() {
    let server = MockServer::start().await;
    ring_provider();
    let api = BotApi::new(&server.uri(), TOKEN);
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getUpdates")))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getFile")))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(
                json!({ "ok": false, "description": "Bad Request: file is too big" }),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/x")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    // A closed port: the transport error would carry the URL without `without_url()`.
    let dead = BotApi::new("http://127.0.0.1:1", TOKEN);
    let updates = api.get_updates(None).await;
    let file = api.get_file("x").await;
    let download = api.download("x").await;
    let dead_updates = dead.get_updates(None).await;
    let dead_file = dead.get_file("x").await;
    let dead_download = dead.download("x").await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let mut displayed = Vec::new();
    let mut debugged = Vec::new();
    macro_rules! record {
        ($result:expr) => {{
            let error = $result.unwrap_err();
            displayed.push(error.to_string());
            debugged.push(format!("{error:?}"));
        }};
    }
    record!(updates);
    record!(file);
    record!(download);
    record!(dead_updates);
    record!(dead_file);
    record!(dead_download);
    for (text, debug) in displayed.into_iter().zip(debugged) {
        for text in [text, debug] {
            assert!(!text.contains("SECRET-TOKEN"), "{text}");
            assert!(!text.contains("123456"), "{text}");
        }
    }
    assert!(!format!("{api:?}").contains("SECRET-TOKEN"));
}

/// One update that does not parse is skipped and the offset moves past it: the good updates
/// around it are handled and the next poll does not ask for the bad one again.
#[tokio::test]
async fn a_malformed_update_is_skipped_and_the_offset_moves_past_it() {
    let server = MockServer::start().await;
    let good = |id: i64, text: &str| json!({ "update_id": id, "message": message(OWNER, "private", json!({ "text": text })) });
    let bad = json!({ "update_id": 2, "message": { "message_id": "not a number" } });
    mount_updates(
        &server,
        ResponseTemplate::new(200).set_body_json(
            json!({ "ok": true, "result": [good(1, "one"), bad, good(3, "three")] }),
        ),
    )
    .await;
    mount_updates(
        &server,
        ResponseTemplate::new(200).set_body_json(json!({ "ok": true, "result": [] })),
    )
    .await;
    let (mut poller, recorder) = poller(&server);
    let first = poller.poll_once().await;
    let second = poller.poll_once().await;
    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    assert_eq!(first.unwrap(), 3);
    assert_eq!(recorder.events().len(), 2, "both good updates arrive");
    second.unwrap();
    let sent = bodies(&requests, "getUpdates");
    assert_eq!(sent[1]["offset"], 4);
}

/// A file whose `Content-Length` is over the cap is refused before its body is read (the
/// body with no length is `a_chunked_download_over_the_cap_is_cut_off`).
#[tokio::test]
async fn a_download_over_the_cap_is_refused() {
    let server = MockServer::start().await;
    ring_provider();
    let api = BotApi::new(&server.uri(), TOKEN);
    let over = usize::try_from(letopis_chat::telegram::MAX_FILE_BYTES).unwrap() + 1;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/big")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0_u8; over]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/file/bot{TOKEN}/small")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1_u8; 10]))
        .mount(&server)
        .await;
    let first = api.download("big").await;
    let second = api.download("small").await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let err = first.unwrap_err();
    assert!(
        matches!(err, letopis_core::error::ChatError::Refused(_)),
        "{err:?}"
    );
    assert_eq!(second.unwrap(), vec![1_u8; 10]);
}

/// A voice note that cannot be fetched and has no text gets a short note back to the user.
#[tokio::test]
async fn a_failed_download_with_no_text_tells_the_owner() {
    let server = MockServer::start().await;
    mount_updates(
        &server,
        updates(vec![message(
            OWNER,
            "private",
            json!({ "voice": { "file_id": "v1", "duration": 3.0 } }),
        )]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/getFile")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/bot{TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({ "ok": true, "result": { "message_id": 1, "date": 0, "chat": { "id": OWNER, "type": "private" } } }),
        ))
        .mount(&server)
        .await;
    let (mut poller, recorder) = poller(&server);
    let polled = poller.poll_once().await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    polled.unwrap();
    assert!(recorder.events().is_empty());
    let sent = bodies(&requests, "sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], OWNER);
    assert!(sent[0]["text"].as_str().unwrap().contains("try again"));
}

/// A chunked body (no `Content-Length`) that runs past the cap is cut off while streaming:
/// a raw TCP stub sends 1 MiB chunks past the limit.
#[tokio::test]
async fn a_chunked_download_over_the_cap_is_cut_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 2048];
        let _ = socket.read(&mut request).await;
        let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let chunk = vec![7_u8; 1024 * 1024];
        for _ in 0..30 {
            let size = format!("{:x}\r\n", chunk.len());
            let sent = async {
                socket.write_all(size.as_bytes()).await?;
                socket.write_all(&chunk).await?;
                socket.write_all(b"\r\n").await
            }
            .await;
            if sent.is_err() {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });
    ring_provider();
    let api = BotApi::new(&base, TOKEN);
    let err = api.download("streamed").await.unwrap_err();
    assert!(
        matches!(err, letopis_core::error::ChatError::Refused(_)),
        "{err:?}"
    );
}
