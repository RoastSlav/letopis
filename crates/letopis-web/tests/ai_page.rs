//! The AI connections page tests that stay here: the session gate and
//! the failed reads — one failing read shows its error message and never a 500,
//! and a failed `sections` read keeps the page without its "Settings" links.
//! The page's card tests moved to `trust_page.rs` with the page's own tests.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode, header};
use letopis_core::admin::ProviderView;
use support::{app, body_text, cookie_form, login, send};

/// An empty request of `method` for `uri`, no headers.
fn request(method: Method, uri: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// 1. The page needs a session: without one it is the login redirect.
#[tokio::test]
async fn the_page_needs_a_session() {
    let app = app().await;
    let response = send(&app.router, request(Method::GET, "/ai")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(location.starts_with("/login"), "{location}");
}

/// 2. A failing `providers` read is the error message — the fixed sentence and
///    the short error — and the page still stands whole, never a 500.
#[tokio::test]
async fn one_failed_read_shows_the_error_and_not_a_500() {
    let app = app().await;
    app.admin.set_fail(&["providers"]);
    let (token, _csrf) = login(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Could not read this: boom"), "{text}");
    assert!(
        text.contains("<h1>AI connections</h1>"),
        "the page stands whole: {text}"
    );
}

/// 3. A failed `sections` read keeps the page whole at 200 and drops every
///    "Settings" link: the section list decides the link, and a
///    read that fails holds no section.
#[tokio::test]
async fn a_failed_sections_read_keeps_the_page_without_settings_links() {
    let app = app().await;
    app.admin.set_providers(Ok(vec![ProviderView {
        name: "codex".into(),
        up: true,
        trusted: false,
        detail: None,
        local: false,
        host: None,
        model: None,
    }]));
    app.admin.set_fail(&["sections"]);
    let (token, _csrf) = login(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("codex"), "{text}");
    assert!(!text.contains("/settings/providers"), "{text}");
}
