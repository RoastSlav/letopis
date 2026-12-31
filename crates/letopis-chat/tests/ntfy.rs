//! The ntfy notifier against a mock server: the request shape, the priority
//! mapping, the bearer token, non-ASCII titles and the error mapping.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use letopis_chat::NtfyNotifier;
use letopis_core::chat::{Push, PushPriority};
use letopis_core::error::ChatError;
use letopis_core::ports::Notifier;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// rustls needs a crypto provider; installing one is the binary's job, so tests install it.
/// ring is deprecated upstream but has no post-quantum replacement yet — one helper per
/// crate (llm and the fetch tests have their own), so each crate's deprecated call and
/// `#[allow]` sit in one place.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A push of `priority` with the standard reminder texts.
fn push(priority: PushPriority) -> Push {
    Push {
        title: "Due reminder".to_string(),
        body: "Buy milk is due today".to_string(),
        priority,
    }
}

/// A notifier for the mock server, with a token when `token` is set.
fn notifier(server: &MockServer, token: Option<&str>) -> NtfyNotifier {
    ring_provider();
    NtfyNotifier::new(
        server.uri(),
        "letopis-reminders".to_string(),
        token.map(str::to_string),
    )
    .unwrap()
}

/// The request shape: POST to the topic, the title, the default priority, the bearer
/// token, the plain-text body — and a high priority maps to `high`.
#[tokio::test]
async fn the_push_has_the_right_shape() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/letopis-reminders"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let notifier = notifier(&server, Some("tok-123"));

    let first = notifier.push(&push(PushPriority::Normal)).await;
    let second = notifier.push(&push(PushPriority::High)).await;

    // The requests are taken and the server dropped before the results' own
    // unwraps and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    first.unwrap();
    second.unwrap();
    assert_eq!(requests.len(), 2);
    for (request, priority) in requests.iter().zip(["default", "high"]) {
        assert_eq!(request.method.as_str(), "POST");
        assert_eq!(request.url.path(), "/letopis-reminders");
        assert_eq!(request.headers["title"], "Due reminder");
        assert_eq!(request.headers["priority"], priority);
        assert_eq!(request.headers["authorization"], "Bearer tok-123");
        assert!(
            request.headers["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/plain"),
            "plain text body, got {:?}",
            request.headers["content-type"]
        );
        assert_eq!(request.body, b"Buy milk is due today");
    }
}

/// Without a token there is no authorization header.
#[tokio::test]
async fn without_a_token_there_is_no_authorization_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let notifier = notifier(&server, None);

    let result = notifier.push(&push(PushPriority::Normal)).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the assert can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();
    assert!(!requests[0].headers.contains_key("authorization"));
}

/// Non-ASCII titles survive: header values carry the bytes as they are.
#[tokio::test]
async fn non_ascii_titles_survive() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let notifier = notifier(&server, None);
    let mut push = push(PushPriority::Normal);
    push.title = "Колата е готова".to_string();

    let result = notifier.push(&push).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the assert can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();
    assert_eq!(requests[0].headers["title"], "Колата е готова");
}

/// A server error (500) is a temporary failure, worth retrying.
#[tokio::test]
async fn a_500_is_temporary() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let notifier = notifier(&server, None);

    let result = notifier.push(&push(PushPriority::Normal)).await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ChatError::Temporary(_)), "got {error:?}");
}
