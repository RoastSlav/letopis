//! The approve POST tests: `POST /plugins/approve` over the
//! canned [`FakeAdmin`] — the fresh step-up, the confirm checkbox, the CSRF
//! token, the posted digest untouched, the port's words as flashes, and the
//! plugins page's review links.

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
use axum::http::header::{COOKIE, HeaderValue, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::{AdminReply, PluginApprovalState, PluginView};
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The 64-hex digest the tests post.
fn digest() -> String {
    "ab".repeat(32)
}

/// One `POST /plugins/approve` with the name, the optional confirm and the
/// digest, the session cookie and the origin the tests send through.
async fn approve_post(
    app: &App,
    token: &str,
    csrf: &str,
    name: &str,
    confirm: bool,
    digest: &str,
) -> Response {
    let mut fields: Vec<(&str, &str)> = vec![("csrf", csrf), ("name", name)];
    if confirm {
        fields.push(("confirm", "yes"));
    }
    fields.push(("digest", digest));
    send(
        &app.router,
        cookie_form(token, Method::POST, "/plugins/approve", &form_body(&fields)),
    )
    .await
}

/// The flash cookie's value from a response's `Set-Cookie`, if it set one.
fn flash_cookie_value(response: &Response) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| {
            let value = value.to_str().ok()?;
            let rest = value.strip_prefix("__Host-letopis_flash=")?;
            Some(rest.split(';').next()?.to_string())
        })
}

/// The flash cookie's decoded text from a response, via the crate's own reader.
fn response_flash(response: &Response) -> Option<String> {
    let value = flash_cookie_value(response)?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    let flash = letopis_web::flash::read(&headers)?;
    Some(flash.text)
}

/// Follow a flash redirect: GET its `Location` carrying the session and the new
/// flash cookie; the body of that page.
async fn follow_flash(app: &App, token: &str, response: Response) -> String {
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let cookie = flash_cookie_value(&response).unwrap_or_default();
    let request = Request::builder()
        .method(Method::GET)
        .uri(&location)
        .header(
            COOKIE,
            format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
        )
        .body(Body::empty())
        .unwrap();
    body_text(send(&app.router, request).await).await
}

/// 1. A stale step-up (more than five minutes after the login) redirects to
///    the step-up page for the review page and calls nothing.
#[tokio::test]
async fn a_stale_step_up_redirects_and_calls_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = approve_post(&app, &token, &csrf, "alpha", true, &digest()).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fplugins%2Falpha%2Freview"
    );
    assert!(app.admin.approve_call_log().is_empty(), "no approve call");
}

/// 2. Approve without the ticked box calls nothing: 303 back to the review
///    page with the error flash "Tick the box to confirm", shown red there.
#[tokio::test]
async fn without_the_checkbox_nothing_is_called_and_an_error_flash_shows() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = approve_post(&app, &token, &csrf, "alpha", false, &digest()).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/plugins/alpha/review");
    assert_eq!(
        response_flash(&response),
        Some("Tick the box to confirm".to_string())
    );
    assert!(app.admin.approve_call_log().is_empty(), "no approve call");
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("Tick the box to confirm"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 3. A digest that is not 64 lowercase hex characters is 400, and the port
///    is never called.
#[tokio::test]
async fn a_bad_digest_is_400() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    for digest in [
        "",
        "abc",
        &"AB".repeat(32),
        &"g".repeat(64),
        &"a".repeat(63),
    ] {
        let response = approve_post(&app, &token, &csrf, "alpha", true, digest).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{digest}");
    }
    assert!(app.admin.approve_call_log().is_empty(), "no approve call");
}

/// 3b. A malformed name is a 400 before anything else uses it: even with a
///     stale step-up the name never reaches a redirect.
#[tokio::test]
async fn a_malformed_name_is_400_before_the_step_up_redirect() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = approve_post(&app, &token, &csrf, "Bad Name", true, &digest()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(app.admin.approve_call_log().is_empty(), "no approve call");
}

/// 4. The posted digest reaches the port unchanged: the handler never
///    recomputes one, even when the canned preview holds a different digest.
#[tokio::test]
async fn the_posted_digest_reaches_the_port_unchanged() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let posted = "cd".repeat(32);
    let response = approve_post(&app, &token, &csrf, "alpha", true, &posted).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.approve_call_log(),
        vec![("alpha".to_string(), posted)],
        "the posted digest, untouched"
    );
}

/// 5. Success is a 303 to `/plugins` with the port's words as an ok flash,
///    shown green on the page. The words say what happens next and carry no
///    digest and no CLI command.
#[tokio::test]
async fn success_redirects_to_plugins_with_the_ports_text() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let text = "approved alpha; turn it on and restart to start it";
    app.admin
        .canned_approve_reply(AdminReply::Done(text.to_string()));
    let response = approve_post(&app, &token, &csrf, "alpha", true, &digest()).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/plugins");
    assert_eq!(response_flash(&response), Some(text.to_string()));
    let page = follow_flash(&app, &token, response).await;
    assert!(
        page.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{page}"
    );
    assert!(page.contains("turn it on and restart"), "{page}");
    assert!(!page.contains(&digest()), "{page}");
}

/// 6. A refusal is an error flash with the port's words, never altered.
#[tokio::test]
async fn a_refusal_is_an_error_flash() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let refused = "plugin: the plugin's files changed since you reviewed them; review it again";
    app.admin
        .canned_approve_reply(AdminReply::Refused(refused.to_string()));
    let response = approve_post(&app, &token, &csrf, "alpha", true, &digest()).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/plugins");
    assert_eq!(response_flash(&response), Some(refused.to_string()));
    assert_eq!(app.admin.approve_call_log().len(), 1);
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("review it again"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 7. Approve needs the CSRF token: missing is 403 and nothing is called.
#[tokio::test]
async fn approve_needs_csrf() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let posted = digest();
    let fields = vec![
        ("name", "alpha"),
        ("confirm", "yes"),
        ("digest", posted.as_str()),
    ];
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/plugins/approve",
            &form_body(&fields),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(app.admin.approve_call_log().is_empty(), "no approve call");
}

/// One plugin block's worth of fields for test 8.
fn plugin_view(name: &str) -> PluginView {
    PluginView {
        name: name.to_string(),
        version: Some("0.1.0".to_string()),
        enabled: true,
        approval: PluginApprovalState::Approved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

/// 8. The plugins page links to the review page for the not-approved and the
///    changed plugins only (the "Review…" link stands beside the
///    card's other actions) — the approved one has no link.
#[tokio::test]
async fn the_plugins_page_links_to_review_for_not_approved_and_changed_plugins_only() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        PluginView {
            approval: PluginApprovalState::NotApproved,
            enabled: false,
            ..plugin_view("unapproved")
        },
        PluginView {
            approval: PluginApprovalState::Changed,
            ..plugin_view("changed")
        },
        PluginView {
            approval: PluginApprovalState::Approved,
            ..plugin_view("approved")
        },
    ]));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/plugins", ""),
        )
        .await,
    )
    .await;
    assert!(
        page.contains("<a class=\"btn btn-secondary\" href=\"/plugins/unapproved/review\">"),
        "{page}"
    );
    assert!(
        page.contains("<a class=\"btn btn-secondary\" href=\"/plugins/changed/review\">"),
        "{page}"
    );
    assert!(
        !page.contains("href=\"/plugins/approved/review\""),
        "the approved plugin has no review link: {page}"
    );
}
