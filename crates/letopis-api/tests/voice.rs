//! `POST /v1/voice` and `GET /v1/voice/{capture}`: the desktop
//! push-to-talk helper's endpoints — the `voice` scope, the raw-audio body, the 12 MiB
//! limit this route alone carries, the trusted rule and the call log.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use jiff::{SignedDuration, Timestamp};
use letopis_core::api_client::{ApiClient, token_hash};
use letopis_core::capture::{CaptureKind, CaptureSource, Enrichment, NewCapture};
use letopis_core::chat::ChannelRef;
use letopis_core::ids::ApiClientId;
use letopis_core::item::Sensitivity;
use letopis_core::job::JobKind;
use letopis_core::ports::{
    ApiClientRepo, AppDirection, AppOutbox, CaptureRepo, JobQueue, NewAppMessage,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{Server, calls_to};

/// One wait's limit: 30 s, then the test fails. A wait that never ends once hung
/// the whole binary for two days; every wait in this file carries this
/// bound, and the bound fails the test as a failure, not a hang.
async fn bounded<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(30), wait)
        .await
        .unwrap_or_else(|_| panic!("{what} never finished within 30 s"))
}

/// Adds a client holding only the `voice` scope, trusted as given; returns its id.
async fn voice_client(server: &Server, name: &str, token: &str, trusted: bool) -> ApiClientId {
    let client = ApiClient {
        id: ApiClientId::new(),
        name: name.to_string(),
        trusted,
        scopes: ["voice".parse().unwrap()].into(),
        created_at: support::at(),
        revoked_at: None,
    };
    server
        .store
        .add_api_client(&client, &token_hash(token))
        .await
        .unwrap();
    client.id
}

/// Posts raw audio bytes with this token; status and JSON body.
async fn post_voice(
    server: &Server,
    token: &str,
    mime: &str,
    body: Vec<u8>,
    query: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .post(format!(
            "http://{}/v1/voice{}",
            server.addr,
            query_string(query)
        ))
        .header(reqwest::header::CONTENT_TYPE, mime)
        .body(body);
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let response = bounded("the voice post", request.send()).await.unwrap();
    let status = response.status();
    let body = bounded("the voice post's body", response.json())
        .await
        .unwrap_or(Value::Null);
    (status, body)
}

/// Posts raw audio bytes with an `Idempotency-Key` header; status and JSON body.
async fn post_voice_keyed(
    server: &Server,
    token: &str,
    key: &str,
    body: &[u8],
) -> (StatusCode, Value) {
    let response = bounded(
        "the keyed voice post",
        reqwest::Client::new()
            .post(format!("http://{}/v1/voice", server.addr))
            .header(reqwest::header::CONTENT_TYPE, "audio/webm")
            .header("Idempotency-Key", key)
            .bearer_auth(token)
            .body(body.to_vec())
            .send(),
    )
    .await
    .unwrap();
    let status = response.status();
    let body = bounded("the keyed voice post's body", response.json())
        .await
        .unwrap_or(Value::Null);
    (status, body)
}

/// The query pairs as a `?a=b&c=d` string.
fn query_string(query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return String::new();
    }
    format!(
        "?{}",
        query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    )
}

/// Gets the status of one capture with this token; status and JSON body.
async fn get_status(
    server: &Server,
    token: &str,
    id: &str,
    after: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new().get(format!(
        "http://{}/v1/voice/{id}{}",
        server.addr,
        after.map(|a| format!("?after={a}")).unwrap_or_default()
    ));
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let response = bounded("the voice status get", request.send())
        .await
        .unwrap();
    let status = response.status();
    let body = bounded("the voice status get's body", response.json())
        .await
        .unwrap_or(Value::Null);
    (status, body)
}

/// Adds one out-row to the user's chat at the harness clock; returns its seq.
async fn add_out_row(server: &Server, text: &str) -> i64 {
    server
        .store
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
            support::at(),
        )
        .await
        .unwrap()
        .seq
}

/// 1. A `voice` client posts audio: 201 with the capture id and the `after` seq read
///    before the capture (an out-row sent first makes `after` its seq), and the call
///    logged with `results == 1`.
#[tokio::test]
async fn a_voice_client_posts_audio_and_gets_a_capture_and_a_seq() {
    let server = Server::start(None).await;
    let desk = voice_client(&server, "desk", "tok-v", true).await;
    let prior = add_out_row(&server, "old").await;
    let (status, body) =
        post_voice(&server, "tok-v", "audio/webm", b"audio-bytes".to_vec(), &[]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body["capture"].is_string(), "{body}");
    assert_eq!(body["after"], prior);
    let logged = calls_to(&server.store, desk, "/v1/voice").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, 201);
    assert_eq!(logged[0].results, 1);
}

/// 2. A body that is not audio is a fixed-text 400.
#[tokio::test]
async fn non_audio_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (status, body) =
        post_voice(&server, "tok-v", "text/plain", b"not audio".to_vec(), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "the body must be audio");
}

/// 2b. The content type is stored normalized: parameters cut, trimmed, lowercased —
/// `Audio/WebM; codecs=opus` is stored as `audio/webm`.
#[tokio::test]
async fn the_content_type_is_stored_normalized() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (status, body) = post_voice(
        &server,
        "tok-v",
        "Audio/WebM; codecs=opus",
        b"x".to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id: letopis_core::ids::CaptureId = body["capture"].as_str().unwrap().parse().unwrap();
    let capture = server.store.capture(id).await.unwrap().unwrap();
    let file = &capture.input.files[0];
    assert_eq!(file.mime, "audio/webm");
    assert_eq!(file.name.as_deref(), Some("voice-desk.webm"));
}

/// 2c. A content type with odd characters is a 400.
#[tokio::test]
async fn an_odd_content_type_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (status, body) = post_voice(&server, "tok-v", "audio/webm!", b"x".to_vec(), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "the body must be audio");
}

/// 2d. the 64-character cap of a content type's halves — a 64-character
///      subtype passes and is stored, a 65-character one is the 400.
#[tokio::test]
async fn the_content_type_halves_carry_64_characters() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let short = "a".to_string() + &"b".repeat(63);
    assert_eq!(short.chars().count(), 64);
    let (status, body) = post_voice(
        &server,
        "tok-v",
        &format!("audio/{short}"),
        b"x".to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id: letopis_core::ids::CaptureId = body["capture"].as_str().unwrap().parse().unwrap();
    let capture = server.store.capture(id).await.unwrap().unwrap();
    assert_eq!(capture.input.files[0].mime, format!("audio/{short}"));
    let long = "a".to_string() + &"b".repeat(64);
    assert_eq!(long.chars().count(), 65);
    let (status, body) = post_voice(
        &server,
        "tok-v",
        &format!("audio/{long}"),
        b"x".to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "the body must be audio");
}

/// 3. An empty body is a 400, even with an audio content type.
#[tokio::test]
async fn an_empty_body_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (status, body) = post_voice(&server, "tok-v", "audio/webm", Vec::new(), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "the recording is empty");
}

/// 4. A duration outside 0–600 seconds, unparseable or not finite, is a 400.
#[tokio::test]
async fn a_bad_duration_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    for bad in ["601", "-1", "abc", "NaN", "inf"] {
        let (status, body) = post_voice(
            &server,
            "tok-v",
            "audio/webm",
            b"x".to_vec(),
            &[("duration", bad)],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(body["error"], "duration must be 0 to 600 seconds", "{bad}");
    }
}

/// 5. Exactly 12 MiB is accepted, a body over it is a 413 on this route, while
///    another route still refuses a 300 KiB body.
#[tokio::test]
async fn over_12_mib_is_413() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let exact = vec![0u8; 12 * 1024 * 1024];
    let (status, body) = post_voice(&server, "tok-v", "audio/webm", exact, &[]).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let big = vec![0u8; 12 * 1024 * 1024 + 1];
    let (status, body) = post_voice(&server, "tok-v", "audio/webm", big, &[]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"], "request body too large");

    let response = bounded(
        "the oversized captures post",
        reqwest::Client::new()
            .post(format!("http://{}/v1/captures", server.addr))
            .bearer_auth("tok-hermes")
            .body("x".repeat(300 * 1024))
            .send(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// 6. The status route follows the capture: pending with no transcript, then the
///    out-row stored after the capture comes back on a poll from `after`.
#[tokio::test]
async fn the_status_route_follows_the_capture() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (_, posted) = post_voice(
        &server,
        "tok-v",
        "audio/webm",
        b"x".to_vec(),
        &[("duration", "3")],
    )
    .await;
    assert_eq!(posted["after"], 0);
    let id = posted["capture"].as_str().unwrap();

    let (status, body) = get_status(&server, "tok-v", id, Some("0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "pending");
    assert_eq!(body["transcript"], Value::Null);
    assert_eq!(body["messages"], json!([]));
    assert_eq!(body["seq"], 0);

    let seq = add_out_row(&server, "receipt").await;
    let (status, body) = get_status(&server, "tok-v", id, Some("0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["messages"], json!([{ "seq": seq, "text": "receipt" }]));
    assert_eq!(body["seq"], seq);
}

/// 7. A capture that is not an `App` capture — and an unknown id — are the same 404.
#[tokio::test]
async fn status_of_a_non_app_capture_is_404() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let capture = server
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Api,
                kind: CaptureKind::Voice,
                raw_text: String::new(),
                files: Vec::new(),
                said_at: support::at(),
                channel: Some("app:owner".to_string()),
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            support::at(),
        )
        .await
        .unwrap();
    let (status, body) = get_status(&server, "tok-v", &capture.id.to_string(), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not found");
    let (status, _) = get_status(
        &server,
        "tok-v",
        &letopis_core::ids::CaptureId::new().to_string(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// 8. An id that does not parse is a 400.
#[tokio::test]
async fn status_with_a_bad_id_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (status, body) = get_status(&server, "tok-v", "not-an-id", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "the capture id is not a valid id");
}

/// 9. An untrusted `voice` client never sees text: with an out-row and a transcript
///    there, `messages` is `[]`, `transcript` is null and `seq` stays `after`.
#[tokio::test]
async fn an_untrusted_voice_client_never_sees_text() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", false).await;
    let (_, posted) = post_voice(&server, "tok-v", "audio/webm", b"x".to_vec(), &[]).await;
    let id: letopis_core::ids::CaptureId = posted["capture"].as_str().unwrap().parse().unwrap();
    add_out_row(&server, "receipt").await;
    server
        .store
        .set_enrichment(
            id,
            &Enrichment {
                transcript: Some("heard you".to_string()),
                ..Enrichment::default()
            },
        )
        .await
        .unwrap();
    let (status, body) = get_status(&server, "tok-v", &id.to_string(), Some("0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["messages"], json!([]));
    assert_eq!(body["transcript"], Value::Null);
    assert_eq!(body["seq"], 0);
}

/// 10. A trusted `voice` client sees the text: the out-row and the transcript.
#[tokio::test]
async fn a_trusted_one_does() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (_, posted) = post_voice(&server, "tok-v", "audio/webm", b"x".to_vec(), &[]).await;
    let id: letopis_core::ids::CaptureId = posted["capture"].as_str().unwrap().parse().unwrap();
    let seq = add_out_row(&server, "receipt").await;
    server
        .store
        .set_enrichment(
            id,
            &Enrichment {
                transcript: Some("heard you".to_string()),
                ..Enrichment::default()
            },
        )
        .await
        .unwrap();
    let (status, body) = get_status(&server, "tok-v", &id.to_string(), Some("0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["messages"], json!([{ "seq": seq, "text": "receipt" }]));
    assert_eq!(body["transcript"], "heard you");
}

/// 11. The request's future is dropped mid-write (the caller hangs up): the send
/// still runs to its end — once the gate opens, the capture, its job and the `In`
/// row exist.
#[tokio::test]
async fn a_disconnect_does_not_cut_send_in_half() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (files, mut started, open) = support::GatedFiles::gated();
    let mut deps = server.deps.clone();
    deps.files = files;
    let app = letopis_api::router(letopis_api::ApiState::new(deps));
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/voice")
        .header(axum::http::header::AUTHORIZATION, "Bearer tok-v")
        .header(axum::http::header::CONTENT_TYPE, "audio/webm")
        .body(axum::body::Body::from(b"audio-bytes".to_vec()))
        .unwrap();
    let mut polling = tokio::spawn(async move {
        use tower::ServiceExt;
        let _ = app.oneshot(request).await;
    });
    // Drive the call until the write has started (it is inside `put`); a
    // `select!` that never fires would hang the binary, so it carries the bound.
    bounded("the voice write starting", async {
        tokio::select! {
            _ = &mut polling => panic!("the call cannot finish while the gate is closed"),
            _ = started.recv() => {}
        }
    })
    .await;
    polling.abort();
    bounded("the gate opening", open.send(())).await.unwrap();

    // The work finished anyway: wait for the capture, then check capture, job, row.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !server
                .store
                .recent_captures(Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 1);
    let job = server
        .store
        .claim(
            &[JobKind::process_capture()],
            support::at(),
            SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(job.is_some(), "the job is queued");
    let rows = server
        .store
        .app_messages_recent("app:owner", 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text, "(voice message)");
}

/// 12. The same `Idempotency-Key` twice: both answer 201 with the stored
///     `capture` and `after`; one capture and one `In` row exist — the resend files
///     once, not twice. Another key is another recording; an empty key is a 400.
#[tokio::test]
async fn a_recording_sent_twice_is_one_capture() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (status, first) = post_voice_keyed(&server, "tok-v", "rec-1", b"audio-bytes").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second) = post_voice_keyed(&server, "tok-v", "rec-1", b"audio-bytes").await;
    assert_eq!(status, StatusCode::CREATED, "a duplicate still answers 201");
    assert_eq!(second["capture"], first["capture"]);
    assert_eq!(second["after"], first["after"]);
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 1, "one capture, not two");
    let rows = server
        .store
        .app_messages_recent("app:owner", 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "no second chat row");
    let (status, other) = post_voice_keyed(&server, "tok-v", "rec-2", b"audio-bytes").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(
        other["capture"], first["capture"],
        "another key is another recording"
    );
    let (status, body) = post_voice_keyed(&server, "tok-v", "", b"audio-bytes").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "key must be 1 to 200 characters");
}

/// 13. A known key with other audio: the entry holds the
///     audio's sha256, so another sum is a new recording — saved, answered 201
///     with its own pair, the entry replaced. The same audio again answers the
///     stored pair.
#[tokio::test]
async fn a_known_key_with_other_audio_is_a_new_recording() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (status, first) = post_voice_keyed(&server, "tok-v", "k1", b"audio-a").await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, again) = post_voice_keyed(&server, "tok-v", "k1", b"audio-a").await;
    assert_eq!(
        again["capture"], first["capture"],
        "the same audio answers the stored pair"
    );
    let (status, second) = post_voice_keyed(&server, "tok-v", "k1", b"audio-b").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(
        second["capture"], first["capture"],
        "other audio is a new recording"
    );
    let (_, same) = post_voice_keyed(&server, "tok-v", "k1", b"audio-b").await;
    assert_eq!(
        same["capture"], second["capture"],
        "the same audio again answers the second pair"
    );
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 2, "two captures, not three");
}

/// 14. A failed `kv_set` never turns the answer into a 500:
///     the capture and its row are saved, the route answers 201 with the pair, and
///     exactly one capture exists — the helper's file is deleted, not sent again.
#[tokio::test]
async fn a_failed_key_store_still_answers_the_pair() {
    use axum::body::Body;
    use axum::http::header::HeaderName;
    use letopis_core::error::StoreError;
    use letopis_testkit::{Hook, HookedStore};
    use tower::ServiceExt;
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let hooked = std::sync::Arc::new(HookedStore::new(server.store.clone(), |name| {
        if name == "kv_set" {
            Hook::Fail(StoreError::Conflict("kv_set refused".into()))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = server.deps.clone();
    deps.store = hooked;
    let app = letopis_api::router(letopis_api::ApiState::new(deps));
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/voice")
        .header(axum::http::header::AUTHORIZATION, "Bearer tok-v")
        .header(axum::http::header::CONTENT_TYPE, "audio/webm")
        .header(HeaderName::from_static("idempotency-key"), "k1")
        .body(Body::from(b"audio-bytes".to_vec()))
        .unwrap();
    let response = bounded("the hooked voice call", app.oneshot(request))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = bounded(
        "the hooked voice answer",
        axum::body::to_bytes(response.into_body(), 64 * 1024),
    )
    .await
    .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["capture"].is_string(), "{body}");
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 1, "one capture");
}

/// 15. A header that is there but not valid text is a 400,
///     never a silent "no key" — the desk helper's bad names go as the audio's
///     sha256 instead, and this route answers what it cannot read.
#[tokio::test]
async fn an_unreadable_key_header_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let response = bounded(
        "the unreadable-key voice post",
        reqwest::Client::new()
            .post(format!("http://{}/v1/voice", server.addr))
            .header(reqwest::header::CONTENT_TYPE, "audio/webm")
            .header(
                "Idempotency-Key",
                reqwest::header::HeaderValue::from_bytes(b"\xff\xfe").unwrap(),
            )
            .bearer_auth("tok-v")
            .body(b"audio-bytes".to_vec())
            .send(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = bounded("the unreadable-key answer", response.json())
        .await
        .unwrap();
    assert_eq!(
        body["error"],
        "the Idempotency-Key header is not valid text"
    );
}

/// 16. The key space is per client: two voice clients with the
///     same key never share an entry — different audio under one key files two
///     captures, and the same audio under one key files two captures too.
#[tokio::test]
async fn the_key_is_per_client() {
    let server = Server::start(None).await;
    voice_client(&server, "desk1", "tok-d1", true).await;
    voice_client(&server, "desk2", "tok-d2", true).await;
    // Different audio under one key: two captures, one per client.
    let (_, a) = post_voice_keyed(&server, "tok-d1", "k1", b"audio-a").await;
    let (_, b) = post_voice_keyed(&server, "tok-d2", "k1", b"audio-b").await;
    assert_ne!(a["capture"], b["capture"]);
    // The same audio under one key: still two captures — the entries are per client.
    let (_, c) = post_voice_keyed(&server, "tok-d1", "k2", b"audio-x").await;
    let (_, d) = post_voice_keyed(&server, "tok-d2", "k2", b"audio-x").await;
    assert_ne!(c["capture"], d["capture"]);
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 4, "two captures in each key space");
}

/// 17. A header of 201 characters is the same 400 as elsewhere.
#[tokio::test]
async fn a_key_of_201_characters_is_400() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (status, body) = post_voice_keyed(&server, "tok-v", &"x".repeat(201), b"audio-bytes").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "key must be 1 to 200 characters");
}

/// 18. The same audio twice WITHOUT a key files two captures, as before the key
///     existed: the key path changes nothing for a sender that
///     sends no key.
#[tokio::test]
async fn the_same_audio_without_a_key_files_twice() {
    let server = Server::start(None).await;
    voice_client(&server, "desk", "tok-v", true).await;
    let (_, first) = post_voice(&server, "tok-v", "audio/webm", b"audio-bytes".to_vec(), &[]).await;
    let (_, second) =
        post_voice(&server, "tok-v", "audio/webm", b"audio-bytes".to_vec(), &[]).await;
    assert_ne!(first["capture"], second["capture"], "no key, two captures");
    let recent = server
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(recent.len(), 2);
}
