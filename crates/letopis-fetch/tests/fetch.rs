//! Integration tests for `letopis-fetch`: URL finding, extraction on fixtures, the SSRF
//! guard, and the HTTP fetcher against a mock server.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use letopis_core::error::FetchError;
use letopis_core::ports::PageFetcher;
use letopis_core::web_page::Price;
use letopis_fetch::{FetchSettings, HttpFetcher, extract, find_urls};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A fixture's raw HTML.
fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

// 4. find_urls trims trailing punctuation and de-duplicates in order.
#[test]
fn find_urls_trims_and_dedupes() {
    let urls = find_urls("see https://a.example/x. and https://a.example/x!");
    assert_eq!(urls, vec!["https://a.example/x".to_string()]);

    let urls = find_urls("plain text, no links here");
    assert!(urls.is_empty());

    let urls = find_urls("(https://b.example/y), http://c.example/z?");
    assert_eq!(
        urls,
        vec![
            "https://b.example/y".to_string(),
            "http://c.example/z".to_string(),
        ]
    );
}

// 1. A product page: Open Graph title and description, meta price, JSON-LD brand and
// specs, og:site_name.
#[test]
fn extract_reads_a_product_page() {
    let page = extract(
        "https://shop.example/mouse",
        "https://shop.example/mouse",
        &fixture("product.html"),
    );

    assert_eq!(page.url, "https://shop.example/mouse");
    assert_eq!(page.final_url, "https://shop.example/mouse");
    assert_eq!(page.title.as_deref(), Some("Wireless Mouse"));
    assert_eq!(page.description.as_deref(), Some("A quiet wireless mouse."));
    assert_eq!(page.site.as_deref(), Some("ShopExample"));
    assert_eq!(
        page.price,
        Some(Price {
            amount: "79.00".to_string(),
            currency: Some("BGN".to_string()),
        })
    );
    assert_eq!(page.brand.as_deref(), Some("Logi"));
    assert_eq!(page.specs.as_deref(), Some("Weight: 95 g; Buttons: 4"));
    assert_eq!(
        page.text.as_deref(),
        Some("Wireless Mouse\nBuy the wireless mouse today.")
    );
}

// 2. An article: text comes from <main>, no nav/header/footer/aside text, no duplicate
// lines.
#[test]
fn extract_takes_text_from_main() {
    let page = extract(
        "https://news.example/story",
        "https://news.example/story",
        &fixture("article.html"),
    );
    let text = page.text.as_deref().expect("article has readable text");

    assert!(text.contains("The Story"));
    assert!(text.contains("First paragraph of the article"));
    assert!(text.contains("Second paragraph with different words entirely."));
    assert!(!text.contains("Nav item"));
    assert!(!text.contains("Site header"));
    assert!(!text.contains("Sidebar aside"));
    assert!(!text.contains("Footer copyright"));

    // The duplicated paragraph appears exactly once.
    let first_count = text
        .lines()
        .filter(|line| line.starts_with("First paragraph"))
        .count();
    assert_eq!(first_count, 1);
}

// 3. A listing: price from microdata wins over JSON-LD; JSON-LD inside @graph is found;
// bad JSON is skipped.
#[test]
fn extract_reads_microdata_and_graph() {
    let page = extract(
        "https://shop.example/list",
        "https://shop.example/list",
        &fixture("listing.html"),
    );

    assert_eq!(page.title.as_deref(), Some("Mouse Listings"));
    assert_eq!(
        page.price,
        Some(Price {
            amount: "12.99".to_string(),
            currency: None,
        })
    );
    assert_eq!(page.brand.as_deref(), Some("GraphBrand"));
    assert_eq!(page.description.as_deref(), Some("Found inside the graph."));
}

/// A fetcher that may talk to the mock server on 127.0.0.1.
fn private_fetcher() -> HttpFetcher {
    common::ring_provider();
    HttpFetcher::new(FetchSettings {
        allow_private: true,
        ..Default::default()
    })
    .unwrap()
}

/// An HTML response of the given body.
fn html(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, "text/html; charset=utf-8")
}

// 5a. A 429 with `Retry-After: 1` is retried once, then the page arrives; two requests
// were made.
#[tokio::test]
async fn retries_once_after_429() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(html(
            "<html><body><main>the page arrived</main></body></html>",
        ))
        .mount(&server)
        .await;

    let url = format!("{}/page", server.uri());
    let result = private_fetcher().fetch(&url).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let page = result.unwrap();

    assert_eq!(page.final_url, url);
    assert_eq!(page.text.as_deref(), Some("the page arrived"));
    assert_eq!(requests.len(), 2);
}

// 5b. Two 429s: the single retry is used, then the site is reported as blocked.
#[tokio::test]
async fn two_429s_are_blocked() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch(&format!("{}/page", server.uri()))
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let error = result.unwrap_err();

    assert_eq!(error, FetchError::Blocked { status: 429 });
    assert_eq!(requests.len(), 2);
}

// 5c. A 404 is not found.
#[tokio::test]
async fn not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch(&format!("{}/gone", server.uri()))
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();

    assert_eq!(error, FetchError::NotFound);
}

// 5d. A PDF is not a readable page.
#[tokio::test]
async fn unsupported_content_type() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/pdf")
                .set_body_bytes(b"%PDF-1.4 fake".to_vec()),
        )
        .mount(&server)
        .await;

    let result = private_fetcher()
        .fetch(&format!("{}/file.pdf", server.uri()))
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();

    assert_eq!(
        error,
        FetchError::Unsupported {
            reason: "application/pdf".to_string()
        }
    );
}

// 6. With default settings the guard refuses loopback, IPv4-mapped loopback and
// non-http URLs, before any request goes out.
#[tokio::test]
async fn guard_refuses_loopback_and_non_http() {
    common::ring_provider();
    let fetcher = HttpFetcher::new(FetchSettings::default()).unwrap();

    let error = fetcher.fetch("http://127.0.0.1/").await.unwrap_err();
    assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");

    let error = fetcher
        .fetch("http://[::ffff:127.0.0.1]/")
        .await
        .unwrap_err();
    assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");

    let error = fetcher.fetch("ftp://x").await.unwrap_err();
    assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");
}
