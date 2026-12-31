//! Integration tests for the search-API backend: Brave Search and
//! SearXNG against a mock server — the request carries the key, the reply is parsed
//! into capped results, failures are typed errors.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use letopis_core::error::WebSearchError;
use letopis_core::ports::{SearchBackendKind, WebSearch};
use letopis_fetch::{ApiSearch, ApiSearchKind, ApiSearchSettings};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The backend under test, for one API kind.
fn backend(kind: ApiSearchKind, base_url: Option<&str>, key: Option<&str>) -> ApiSearch {
    // reqwest is built with rustls-no-provider (R10); the client needs one installed.
    common::ring_provider();
    ApiSearch::new(ApiSearchSettings {
        kind,
        base_url: base_url.map(str::to_string),
        api_key: key.map(str::to_string),
        timeout_secs: 5,
    })
    .unwrap()
}

/// The Brave request carries the subscription key; its reply is parsed into results.
#[tokio::test]
async fn brave_search_sends_the_key_and_parses_results() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/res/v1/web/search"))
        .and(query_param("q", "GoPasta closing time"))
        .and(header("x-subscription-token", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "web": {"results": [
                {"title": "GoPasta — closing time", "url": "https://gopasta.example/hours",
                 "description": "Open until 22:00."}
            ]}
        })))
        .mount(&server)
        .await;
    let search = backend(
        ApiSearchKind::Brave,
        Some(&format!("{}/res/v1/web/search", server.uri())),
        Some("test-key"),
    );

    let result = search.search("GoPasta closing time").await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let results = result.unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].title, "GoPasta — closing time");
    assert_eq!(results[0].url, "https://gopasta.example/hours");
    assert_eq!(results[0].snippet, "Open until 22:00.");
    assert_eq!(search.backend(), SearchBackendKind::Api);
    assert_eq!(search.name(), "brave");
}

/// A SearXNG instance answers in its JSON format; `content` is the snippet.
#[tokio::test]
async fn searxng_search_parses_its_own_format() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "VORTA on GitHub"))
        .and(query_param("format", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"title": "VORTA", "url": "https://github.example/vorta",
                 "content": "The VORTA project on GitHub."}
            ]
        })))
        .mount(&server)
        .await;
    let search = backend(ApiSearchKind::SearXng, Some(&server.uri()), None);

    let result = search.search("VORTA on GitHub").await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let results = result.unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].url, "https://github.example/vorta");
    assert_eq!(results[0].snippet, "The VORTA project on GitHub.");
    assert_eq!(search.name(), "searxng");
}

/// A refused endpoint (HTTP 429) is an unavailable error, not a panic or a silent
/// empty list.
#[tokio::test]
async fn a_refused_endpoint_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let search = backend(ApiSearchKind::SearXng, Some(&server.uri()), None);

    let result = search.search("anything").await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let err = result.unwrap_err();

    assert!(matches!(err, WebSearchError::Unavailable(_)), "got {err:?}");
}

/// A reply without a results list is a bad response; results without a URL are
/// dropped.
#[tokio::test]
async fn malformed_replies_are_typed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"nope": true})))
        .mount(&server)
        .await;
    let search = backend(ApiSearchKind::SearXng, Some(&server.uri()), None);
    let result = search.search("anything").await;
    // The server is dropped before the assert can panic.
    drop(server);
    assert!(matches!(result, Err(WebSearchError::BadResponse(_))));

    let server2 = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {"title": "no url", "content": "x"},
                {"title": "with url", "url": "https://ok.example", "content": "y"}
            ]
        })))
        .mount(&server2)
        .await;
    let search2 = backend(ApiSearchKind::SearXng, Some(&server2.uri()), None);
    let result = search2.search("anything").await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server2);
    let results = result.unwrap();
    assert_eq!(results.len(), 1, "the URL-less result is dropped");
    assert_eq!(results[0].url, "https://ok.example");
}

/// An empty query is refused before any request goes out.
#[tokio::test]
async fn an_empty_query_is_refused() {
    let search = backend(ApiSearchKind::SearXng, Some("http://127.0.0.1:9"), None);
    assert!(matches!(
        search.search("   ").await,
        Err(WebSearchError::BadResponse(_))
    ));
}

/// A redirect is not followed — the subscription token never
/// travels to another host; the 3xx is the error, and the target sees nothing.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/stolen", target.address())),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&target)
        .await;
    let search = backend(
        ApiSearchKind::Brave,
        Some(&format!("{}/res/v1/web/search", server.uri())),
        Some("test-key"),
    );

    let result = search.search("GoPasta closing time").await;
    // The requests are taken and the servers dropped before the result's own
    // unwrap and the asserts can panic.
    let seen = target.received_requests().await.unwrap_or_default();
    drop(target);
    drop(server);
    let err = result.unwrap_err();

    assert!(
        matches!(err, WebSearchError::Unavailable(_)),
        "the 3xx is refused: {err:?}"
    );
    assert!(seen.is_empty(), "the token never followed: {seen:?}");
}

/// A reply over the 2 MB cap is refused, not buffered whole.
#[tokio::test]
async fn an_oversized_reply_is_refused() {
    let server = MockServer::start().await;
    let big = "x".repeat(3 * 1024 * 1024);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(big))
        .mount(&server)
        .await;
    let search = backend(
        ApiSearchKind::Brave,
        Some(&format!("{}/res/v1/web/search", server.uri())),
        Some("test-key"),
    );

    let result = search.search("GoPasta closing time").await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let err = result.unwrap_err();

    assert!(
        matches!(err, WebSearchError::BadResponse(_)),
        "the oversized reply is refused: {err:?}"
    );
}
