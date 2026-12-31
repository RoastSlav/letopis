//! The pending bar: the session middleware reads the count for a
//! settings-area HTML `GET` and the layout draws the bar above the heading while
//! changes wait — "3 changes wait for a restart." with "Restart Letopis…" to the
//! question page and "See them" to the history; no bar at zero, none on the
//! question or the wait page, and a failed read hides the bar and not the page.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::HeaderValue;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, LOCATION};
use axum::response::Response;
use letopis_core::admin::{ClientView, ProviderView};
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// A `GET` with `Accept: text/html` — the one request the session middleware
/// reads the counts for.
async fn html_get(app: &App, token: &str, uri: &str) -> Response {
    let mut request = cookie_form(token, Method::GET, uri, "");
    request
        .headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("text/html"));
    send(&app.router, request).await
}

/// Every page of the settings area, the bar's stage: the index, the history,
/// the area's own pages — and, since, the add page `/clients/new`.
const AREA_PAGES: &[&str] = &[
    "/settings",
    "/settings/history",
    "/clients",
    "/clients/new",
    "/collector",
    "/secrets",
    "/plugins",
    "/ai",
    "/tasks",
    "/usage",
];

/// 1. No change, no bar: the default fake holds 0 waiting, so no settings-area
///    page carries the bar, and the index keeps its quiet restart link.
#[tokio::test]
async fn no_change_no_bar() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for path in AREA_PAGES {
        let response = html_get(&app, &token, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let text = body_text(response).await;
        assert!(
            !text.contains("wait for a restart"),
            "{path}: nothing waits, no bar: {text}"
        );
    }
    let index = body_text(html_get(&app, &token, "/settings").await).await;
    assert!(
        index.contains(">Restart Letopis…</a>"),
        "the quiet link stands on the index: {index}"
    );
}

/// 2. A saved change shows the bar on every settings page: three changes wait,
///    and every page of the area carries the bar with its words and the two
///    actions; the question page and the wait page carry none, and a request
///    without the HTML `Accept` reads nothing.
#[tokio::test]
async fn a_saved_change_shows_the_bar_on_every_settings_page() {
    let app = app().await;
    app.admin.set_pending(Ok(3));
    let (token, _csrf) = login(&app).await;
    // The one form, first: "1 change waits for a restart."
    app.admin.set_pending(Ok(1));
    let one = body_text(html_get(&app, &token, "/settings").await).await;
    assert!(one.contains("1 change waits for a restart."), "{one}");
    app.admin.set_pending(Ok(3));
    for path in AREA_PAGES {
        let response = html_get(&app, &token, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let text = body_text(response).await;
        assert!(
            text.contains("3 changes wait for a restart."),
            "{path}: {text}"
        );
        assert!(
            text.contains("<a class=\"btn btn-small btn-secondary\" href=\"/settings/apply\">Restart Letopis…</a>"),
            "{path}: {text}"
        );
        assert!(
            text.contains(
                "<a class=\"btn btn-small btn-quiet\" href=\"/settings/history\">See them</a>"
            ),
            "{path}: {text}"
        );
    }
    // The question page and the wait page carry no bar (the middleware does
    // not read them).
    for path in ["/settings/apply", "/settings/restarting"] {
        let response = html_get(&app, &token, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let text = body_text(response).await;
        assert!(
            !text.contains("wait for a restart"),
            "{path}: no bar there: {text}"
        );
    }
    // A request without the HTML `Accept` reads nothing: no bar stands.
    let plain = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings", ""),
        )
        .await,
    )
    .await;
    assert!(
        !plain.contains("wait for a restart"),
        "no Accept header, no read: {plain}"
    );
}

/// 3. A failed read hides the bar and not the page: the fake's count read
///    fails, the settings page stands whole without the bar.
#[tokio::test]
async fn a_failed_read_hides_the_bar_and_not_the_page() {
    let app = app().await;
    app.admin
        .set_pending(Err(letopis_core::ports::AdminError("boom".to_string())));
    let (token, _csrf) = login(&app).await;
    let response = html_get(&app, &token, "/settings").await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(
        !text.contains("wait for a restart"),
        "the bar hides: {text}"
    );
    assert!(text.contains(">Settings</h1>"), "the page stands: {text}");
}

/// 4. only the settings pages read the count — with
///    three waiting, `/`, `/items` and `/inbox` show no bar and the call log
///    holds no `pending_settings_changes`.
#[tokio::test]
async fn only_settings_pages_read_the_count() {
    let app = app().await;
    app.admin.set_pending(Ok(3));
    let (token, _csrf) = login(&app).await;
    for path in ["/", "/items", "/inbox"] {
        let response = html_get(&app, &token, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let text = body_text(response).await;
        assert!(
            !text.contains("wait for a restart"),
            "{path}: no bar outside the settings area: {text}"
        );
    }
    let log = app.admin.calls_log();
    assert!(
        !log.contains(&"pending_settings_changes"),
        "outside the settings area the count is never read: {log:?}"
    );
}

/// 5. the area's sub-pages follow the parent — the
///    plugin review page carries the bar like `/plugins` — and the question
///    pages (every page of `pages/confirm.rs`) carry none. the
///    client's page `/clients/c/{name}` is an area page too.
#[tokio::test]
async fn the_review_page_carries_the_bar_and_the_question_pages_none() {
    let app = app().await;
    app.admin.set_pending(Ok(3));
    app.admin.set_providers(Ok(vec![ProviderView {
        name: "alpha".into(),
        up: true,
        trusted: false,
        detail: None,
        local: false,
        host: None,
        model: None,
    }]));
    app.admin.set_clients(Ok(vec![ClientView {
        name: "cli".into(),
        trusted: false,
        scopes: std::collections::BTreeSet::new(),
        created_at: fixtures::ts("2026-12-01T10:00:00Z"),
        revoked_at: None,
        last_call: None,
    }]));
    let (token, _csrf) = login(&app).await;
    // The review page, like its parent: the bar stands with its words.
    let review = html_get(&app, &token, "/plugins/alpha/review").await;
    assert_eq!(review.status(), StatusCode::OK);
    let text = body_text(review).await;
    assert!(
        text.contains("3 changes wait for a restart."),
        "the review page carries the bar: {text}"
    );
    // the client's page is a settings-area page too, so it carries
    // the bar like `/clients`.
    let client = html_get(&app, &token, "/clients/c/cli").await;
    assert_eq!(client.status(), StatusCode::OK);
    let text = body_text(client).await;
    assert!(
        text.contains("3 changes wait for a restart."),
        "the client's page carries the bar: {text}"
    );
    // Every question page: the bar stays away.
    for path in [
        "/settings/apply",
        "/trust/trust?provider=alpha",
        "/clients/trust?name=cli",
        "/clients/revoke?name=cli",
    ] {
        let response = html_get(&app, &token, path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let text = body_text(response).await;
        assert!(
            !text.contains("wait for a restart"),
            "{path}: no bar on a question page: {text}"
        );
    }
}

/// 6. the index's quiet "Restart Letopis…" link stands
///    only when no bar is drawn — with changes waiting the bar's own link is
///    the one, and at zero or on a failed read the quiet link stands.
#[tokio::test]
async fn the_quiet_link_stands_only_when_no_bar_is_drawn() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    // Waiting: the bar's link is the one "Restart Letopis…", in main; the
    // quiet link steps aside.
    app.admin.set_pending(Ok(3));
    let text = body_text(html_get(&app, &token, "/settings").await).await;
    assert_eq!(
        text.matches(">Restart Letopis…</a>").count(),
        1,
        "exactly one link waits: {text}"
    );
    assert!(
        text.contains(
            "<a class=\"btn btn-small btn-secondary\" href=\"/settings/apply\">Restart Letopis…</a>"
        ),
        "the one is the bar's, in main: {text}"
    );
    assert!(
        !text.contains("head-link\" href=\"/settings/apply\""),
        "the quiet link steps aside: {text}"
    );
    // Nothing waiting: no bar, the quiet link stands.
    app.admin.set_pending(Ok(0));
    let text = body_text(html_get(&app, &token, "/settings").await).await;
    assert!(
        !text.contains("wait for a restart"),
        "no bar at zero: {text}"
    );
    assert!(
        text.contains("<a class=\"head-link\" href=\"/settings/apply\">Restart Letopis…</a>"),
        "the quiet link stands: {text}"
    );
    // A failed read: no bar, the quiet link stands.
    app.admin
        .set_pending(Err(letopis_core::ports::AdminError("boom".to_string())));
    let text = body_text(html_get(&app, &token, "/settings").await).await;
    assert!(
        !text.contains("wait for a restart"),
        "no bar on a failed read: {text}"
    );
    assert!(
        text.contains("<a class=\"head-link\" href=\"/settings/apply\">Restart Letopis…</a>"),
        "the quiet link stands: {text}"
    );
}

/// 7. `/trust` is the old address, a redirect — not a
///    settings page: an HTML GET of it reads no pending count.
#[tokio::test]
async fn the_old_trust_address_reads_no_count() {
    let app = app().await;
    app.admin.set_pending(Ok(3));
    let (token, _csrf) = login(&app).await;
    let response = html_get(&app, &token, "/trust").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/ai");
    let log = app.admin.calls_log();
    assert!(
        !log.contains(&"pending_settings_changes"),
        "the old address reads no count: {log:?}"
    );
}
