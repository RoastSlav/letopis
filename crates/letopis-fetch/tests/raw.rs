//! `HttpFetcher::fetch_raw`: the raw-bytes fetch the price-list refresh
//! uses — guarded, status-mapped, and capped. Against a mock server on 127.0.0.1; no
//! real network.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use letopis_core::error::FetchError;
use letopis_core::ports::PageFetcher;
use letopis_fetch::{FetchSettings, HttpFetcher};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A fetcher that may talk to the mock server on 127.0.0.1.
fn private_fetcher() -> HttpFetcher {
    common::ring_provider();
    HttpFetcher::new(FetchSettings {
        allow_private: true,
        ..FetchSettings::default()
    })
    .unwrap()
}

/// A body at or under the cap comes back byte for byte.
#[tokio::test]
async fn a_small_body_comes_back_unchanged() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path("/prices.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string(r#"{"gpt-4o": {"input_cost_per_token": 2.5e-6}}"#),
        )
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch_raw(&format!("{}/prices.json", server.uri()), 1024)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let bytes = result.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&bytes),
        r#"{"gpt-4o": {"input_cost_per_token": 2.5e-6}}"#
    );
}

/// A body over the cap is refused with [`FetchError::TooLarge`], not truncated.
#[tokio::test]
async fn an_oversized_body_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path("/big.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string("x".repeat(2048)),
        )
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch_raw(&format!("{}/big.json", server.uri()), 1024)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(
        matches!(error, FetchError::TooLarge { limit: 1024 }),
        "got {error:?}"
    );
}

/// The price-list fetch sends a generic product UA and a JSON Accept,
/// and no `Accept-Language` — the browser defaults would identify the user.
#[tokio::test]
async fn the_data_fetch_headers_are_generic() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path("/prices.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch_raw(&format!("{}/prices.json", server.uri()), 1024)
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();

    let headers = &requests[0].headers;
    assert_eq!(
        headers
            .get("user-agent")
            .and_then(|value| value.to_str().ok()),
        Some("letopis")
    );
    assert_eq!(
        headers.get("accept").and_then(|value| value.to_str().ok()),
        Some("application/json")
    );
    assert!(
        !headers.contains_key("accept-language"),
        "no Accept-Language is sent: {headers:?}"
    );
}

/// The generic data-file headers did not change page fetching: it still looks like a
/// browser.
#[tokio::test]
async fn the_page_fetch_still_looks_like_a_browser() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path("/page"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<html><head><title>t</title></head><body>x</body></html>"),
        )
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch(&format!("{}/page", server.uri()))
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();

    let headers = &requests[0].headers;
    assert!(
        headers
            .get("user-agent")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("Mozilla")),
        "the browser UA is sent: {headers:?}"
    );
    assert!(headers.contains_key("accept-language"));
}

/// A missing list is not found (the status mapping is shared with page fetching).
#[tokio::test]
async fn a_missing_body_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path("/gone.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch_raw(&format!("{}/gone.json", server.uri()), 1024)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, FetchError::NotFound), "got {error:?}");
}
