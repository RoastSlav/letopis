//! The web login's HTTP tests: the session cookie, `safe_next`, the
//! origin guard, login, logout and the session middleware.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod auth_http_support;
mod auth_support;
mod support;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::http::header::{COOKIE, HOST, HeaderValue, ORIGIN};
use axum::http::{Method, StatusCode};
use axum::routing::post;
use letopis_web::cookie::{clear_cookie, read_token, session_cookie};
use letopis_web::csrf::MAX_BODY;
use letopis_web::login::safe_next;
use tower::ServiceExt;

use support::{send, send_bare};

/// A header map with one `Cookie` header.
fn headers_with(cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(COOKIE, HeaderValue::from_str(cookie).unwrap());
    headers
}

/// An empty request of `method` for `uri`, no headers.
fn request(method: Method, uri: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// 1. The session cookie carries every `__Host-` flag: prefix, `Secure`,
///    `HttpOnly`, `SameSite=Strict`, `Path=/`, no `Domain`, `Max-Age=2592000`.
#[test]
fn the_cookie_has_every_required_flag() {
    assert_eq!(
        session_cookie("tok"),
        "__Host-letopis_session=tok; Max-Age=2592000; Path=/; Secure; HttpOnly; SameSite=Strict"
    );
}

/// 2. The clear cookie keeps the same attributes and expires the session.
#[test]
fn the_clear_cookie_expires_it() {
    assert_eq!(
        clear_cookie(),
        "__Host-letopis_session=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict"
    );
}

/// 3. The FIRST cookie of the exact name wins, across every `Cookie` header.
#[test]
fn read_token_takes_the_first_cookie_of_that_name() {
    let mut headers = HeaderMap::new();
    headers.append(
        COOKIE,
        HeaderValue::from_static(
            "other=1; __Host-letopis_session=aaaa; __Host-letopis_session=bbbb",
        ),
    );
    headers.append(
        COOKIE,
        HeaderValue::from_static("__Host-letopis_session=cccc"),
    );
    assert_eq!(read_token(&headers).as_deref(), Some("aaaa"));
}

/// 4. Junk (non-hex), an over-long value and no cookie at all are `None`; a
///    128-byte hex value is kept.
#[test]
fn read_token_refuses_junk_and_long_values() {
    assert_eq!(read_token(&headers_with("__Host-letopis_session=zz")), None);
    assert_eq!(read_token(&headers_with("__Host-other=aaaa")), None);
    assert_eq!(read_token(&HeaderMap::new()), None);
    let long = "a".repeat(129);
    assert_eq!(
        read_token(&headers_with(&format!("__Host-letopis_session={long}"))),
        None
    );
    let exact = "a".repeat(128);
    assert_eq!(
        read_token(&headers_with(&format!("__Host-letopis_session={exact}"))).as_deref(),
        Some(exact.as_str())
    );
}

/// 5. Local paths stay as they are.
#[test]
fn safe_next_keeps_local_paths() {
    assert_eq!(safe_next("/items?kind=task"), "/items?kind=task");
    assert_eq!(safe_next("/"), "/");
    assert_eq!(safe_next("/a/b"), "/a/b");
}

/// 6. Open redirects, backslashes, control characters, non-ASCII, percent-encoded
///    CR/LF/tab and over-long values are all refused as `/`.
#[test]
fn safe_next_refuses_open_redirects() {
    let long = format!("/{}", "x".repeat(300));
    for raw in [
        "//evil.test",
        "/\\evil.test",
        "https://evil.test",
        "evil",
        "/%0d%0aSet-Cookie:x",
        "/x%0Db",
        long.as_str(),
        "",
        "/\tevil",
        "/\t/evil.test",
        "/a b",
        "/é",
    ] {
        assert_eq!(safe_next(raw), "/", "{raw:?}");
    }
}

/// 7. A POST without an `Origin` header is the 403 error page: the
///     guard's own reason text, and the anonymous shell — no session to prove.
#[tokio::test]
async fn a_post_without_origin_is_forbidden() {
    let app = app().await;
    let mut req = request(Method::POST, "/healthz");
    req.headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    let response = send_bare(&app.router, req).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not allowed</h1>"), "{text}");
    assert!(text.contains("Forbidden"), "{text}");
    assert!(text.contains("Back to the start"), "{text}");
    assert!(!text.contains("<nav"), "{text}");
}

/// 8. A POST from a foreign origin is 403.
#[tokio::test]
async fn a_post_with_a_foreign_origin_is_forbidden() {
    let app = app().await;
    let mut req = request(Method::POST, "/healthz");
    req.headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://evil.test"));
    assert_eq!(
        send_bare(&app.router, req).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// 9. `Origin: null` is 403.
#[tokio::test]
async fn origin_null_is_forbidden() {
    let app = app().await;
    let mut req = request(Method::POST, "/healthz");
    req.headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("null"));
    assert_eq!(
        send_bare(&app.router, req).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// 10. A POST without a `Host` header is 403.
#[tokio::test]
async fn a_post_without_host_is_forbidden() {
    let app = app().await;
    let mut req = request(Method::POST, "/healthz");
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://letopis.test"));
    assert_eq!(
        send_bare(&app.router, req).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// 11. A matching origin passes the guard: the request reaches the routing
///     (a POST to the health probe is 405, not 403).
#[tokio::test]
async fn a_matching_origin_passes_the_guard_to_routing() {
    let app = app().await;
    assert_eq!(
        send(&app.router, request(Method::POST, "/healthz"))
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}

/// 12. GET needs no origin at all.
#[tokio::test]
async fn get_requests_need_no_origin() {
    let app = app().await;
    assert_eq!(
        send_bare(&app.router, request(Method::GET, "/healthz"))
            .await
            .status(),
        StatusCode::OK
    );
}

/// 13. More than one `Origin` header is 403: a duplicate is refused, not picked
///     between.
#[tokio::test]
async fn two_origin_headers_are_forbidden() {
    let app = app().await;
    let mut req = request(Method::POST, "/healthz");
    req.headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://letopis.test"));
    req.headers_mut()
        .append(ORIGIN, HeaderValue::from_static("http://evil.test"));
    assert_eq!(
        send_bare(&app.router, req).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// 14. The port is part of the authority: `Host` with the port matches an
///     `Origin` with the same port; a mismatched port is 403.
#[tokio::test]
async fn host_with_a_port_matches_an_origin_with_the_same_port() {
    let app = app().await;
    let mut matching = request(Method::POST, "/healthz");
    matching
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test:8791"));
    matching
        .headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://letopis.test:8791"));
    assert_eq!(
        send_bare(&app.router, matching).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let mut mismatched = request(Method::POST, "/healthz");
    mismatched
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    mismatched
        .headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://letopis.test:8791"));
    assert_eq!(
        send_bare(&app.router, mismatched).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// 15. A body over the 16 KiB limit is 413, through a route that reads its
///     body (the real `POST /login` covers this again).
#[tokio::test]
async fn a_body_over_16_kib_is_413_through_a_body_reading_route() {
    async fn echo(body: String) -> String {
        body.len().to_string()
    }
    let router = Router::new()
        .route("/x", post(echo))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY));
    let big = Request::builder()
        .method(Method::POST)
        .uri("/x")
        .body(Body::from(vec![0u8; MAX_BODY + 1]))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(big).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let small = Request::builder()
        .method(Method::POST)
        .uri("/x")
        .body(Body::from(vec![0u8; MAX_BODY]))
        .unwrap();
    assert_eq!(
        router.oneshot(small).await.unwrap().status(),
        StatusCode::OK
    );
}

use std::sync::Arc;
use std::time::Duration;

use axum::http::header::{
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, REFERRER_POLICY, RETRY_AFTER, SET_COOKIE,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::ports::{Clock, WebAuthRepo};
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::password::PasswordParams;
use letopis_web::auth::service::AuthService;
use letopis_web::auth::totp::{code_at, step_of};

use auth_http_support::{InjectedRepo, app_uninitialised};
use auth_support::{PASSWORD, WRONG_PASSWORD, code_now, seed};
use support::{
    App, app, body_text, cookie_form, form_body, login_request, login_request_with, parts,
    seed_credentials, session_cookie_value,
};

/// Every route the router keeps behind the session middleware. Checked against
/// `lib.rs` by eye: the two step-up routes and the sensitive toggle join
/// the logout and the fallback; the status page and its redirect,
/// the change log's list and run page, the undo POSTs, the items list, the item page, the item
/// editor's four routes, the pages and history,
/// the inbox's page and press route and the settings index and section
/// page join the pages merge; the settings set and unset POSTs, the settings history page and the undo POST, the
/// settings apply POST and the restart wait page, the trust page and
/// its two POST routes, the clients list and its five
/// POST routes, the secrets and plugins pages
/// and the plugin actions — the review page and the approve, enable and disable
/// POSTs — join with them, and so do the AI connections and AI tasks
/// pages, the usage page and the collector settings page and its
/// save POST.
const PROTECTED: &[(Method, &str)] = &[
    (Method::POST, "/logout"),
    (Method::GET, "/stepup"),
    (Method::POST, "/stepup"),
    (Method::POST, "/session/sensitive"),
    (Method::GET, "/"),
    (Method::GET, "/status"),
    (Method::GET, "/inbox"),
    (Method::POST, "/inbox/press"),
    (Method::GET, "/log"),
    (Method::GET, "/items"),
    (Method::GET, "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"),
    (Method::GET, "/log/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"),
    (
        Method::POST,
        "/log/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/undo",
    ),
    (
        Method::POST,
        "/log/change/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/undo",
    ),
    (
        Method::GET,
        "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/edit",
    ),
    (
        Method::POST,
        "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/edit",
    ),
    (
        Method::GET,
        "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/edit/saved",
    ),
    (
        Method::POST,
        "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/sensitivity",
    ),
    (
        Method::POST,
        "/items/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6/status",
    ),
    (Method::GET, "/pages"),
    (Method::GET, "/pages/019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"),
    (Method::GET, "/history"),
    (Method::GET, "/settings"),
    (Method::GET, "/settings/history"),
    (Method::GET, "/settings/providers"),
    (Method::POST, "/settings/set"),
    (Method::POST, "/settings/unset"),
    (Method::POST, "/settings/undo"),
    (Method::POST, "/settings/apply"),
    (Method::GET, "/settings/restarting"),
    (Method::GET, "/trust"),
    (Method::POST, "/trust/trust"),
    (Method::POST, "/trust/untrust"),
    (Method::GET, "/clients"),
    (Method::GET, "/clients/new"),
    (Method::GET, "/clients/c/hermes"),
    (Method::POST, "/clients/add"),
    (Method::POST, "/clients/revoke"),
    (Method::POST, "/clients/scopes"),
    (Method::POST, "/clients/trust"),
    (Method::POST, "/clients/untrust"),
    (Method::GET, "/collector"),
    (Method::POST, "/collector/save"),
    (Method::GET, "/secrets"),
    (Method::GET, "/plugins"),
    (Method::GET, "/plugins/alpha/review"),
    (Method::POST, "/plugins/approve"),
    (Method::POST, "/plugins/enable"),
    (Method::POST, "/plugins/disable"),
    (Method::GET, "/ai"),
    (Method::GET, "/tasks"),
    (Method::GET, "/usage"),
    // The chat's routes: the page, the poll the page runs, the
    // send, the press, the upload and the picture the answer's cards carry.
    (Method::GET, "/chat"),
    (Method::GET, "/chat/messages"),
    (Method::POST, "/chat/send"),
    (Method::POST, "/chat/press"),
    (Method::POST, "/chat/upload"),
    (
        Method::GET,
        "/chat/file/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ),
    // An unknown path: the fallback lives inside `protected` too.
    (Method::GET, "/definitely/not/here"),
];

/// A failed app: the session lookup fails, everything else works.
async fn failing_app() -> App {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let repo = Arc::new(InjectedRepo::new(store.clone()).with_fail_session());
    let service = Arc::new(
        AuthService::new(repo, Arc::new(auth_support::FixedSeed), clock.clone())
            .with_params(PasswordParams::for_tests()),
    );
    parts(store, clock, service)
}

/// The four security headers and `no-store` on a response.
fn assert_security_headers(response: &Response) {
    let headers = response.headers();
    assert_eq!(
        headers[CONTENT_SECURITY_POLICY],
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
    );
    assert_eq!(headers[X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[REFERRER_POLICY], "same-origin");
    assert_eq!(headers[X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[axum::http::header::CACHE_CONTROL], "no-store");
}

/// 16. Without a cookie, `GET /` redirects to the login page with `next`.
#[tokio::test]
async fn no_cookie_redirects_to_login_with_next() {
    let app = app().await;
    let response = send(&app.router, request(Method::GET, "/")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/login?next=%2F");
}

/// 17. Every protected route (and an unknown path) redirects without a session.
#[tokio::test]
async fn every_protected_route_redirects_without_a_session() {
    let app = app().await;
    for (method, path) in PROTECTED {
        let response = send(&app.router, request(method.clone(), path)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{method} {path}");
        let location = response.headers()[LOCATION].to_str().unwrap();
        assert!(
            location.starts_with("/login"),
            "{method} {path}: {location}"
        );
    }
}

/// 18. The public routes stay public: health, static assets, the login page.
#[tokio::test]
async fn public_routes_stay_public() {
    let app = app().await;
    for path in ["/healthz", "/static/app.css", "/login"] {
        let response = send(&app.router, request(Method::GET, path)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}

/// 19. A good login sets the `__Host-` cookie and redirects to `next`.
#[tokio::test]
async fn a_good_login_sets_the_cookie_and_redirects() {
    let app = app().await;
    let code = code_now(&app.clock);
    let response = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/");
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.starts_with("__Host-letopis_session=")
            && cookie.contains("Max-Age=2592000; Path=/; Secure; HttpOnly; SameSite=Strict"),
        "{cookie}"
    );
}

/// 20. The page after login is readable with the cookie from the login response.
#[tokio::test]
async fn the_page_after_login_is_readable() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let response = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    // The placeholder page is gone: `/` is the start page.
    assert!(body_text(response).await.contains("<h1>Home</h1>"));
}

/// 21. The four refusals — a wrong password, a wrong
///     code, a used code and a wrong recovery code — answer the same status,
///     bytes and headers, so no answer says which factor was wrong; the
///     uninitialised store answers 200 with the not-set-up page for GET and
///     POST alike (one loosening).
#[tokio::test]
async fn refusals_are_byte_identical() {
    let app = app().await;
    let bare = app_uninitialised().await;
    // A used code: the login claims the current step, the same code posted
    // again is a replay.
    let code = code_now(&app.clock);
    let first = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    assert_eq!(
        first.status(),
        StatusCode::SEE_OTHER,
        "the login claims the step"
    );
    let used_code = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let wrong_password = send(
        &app.router,
        login_request(WRONG_PASSWORD, &code_now(&app.clock), "/"),
    )
    .await;
    let wrong_code = send(&app.router, login_request(PASSWORD, "111111", "/")).await;
    let wrong_recovery = send(
        &app.router,
        login_request(PASSWORD, "ffff-ffff-ffff-ffff", "/"),
    )
    .await;
    let refusals = [&used_code, &wrong_password, &wrong_code, &wrong_recovery];
    for response in &refusals {
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let headers: Vec<Vec<(String, String)>> = refusals
        .iter()
        .map(|response| headers_without_date(response))
        .collect();
    assert_eq!(headers[0], headers[1], "used code vs wrong password");
    assert_eq!(headers[0], headers[2], "used code vs wrong code");
    assert_eq!(headers[0], headers[3], "used code vs wrong recovery code");
    let body_used = body_text(used_code).await;
    let body_wrong_password = body_text(wrong_password).await;
    let body_wrong_code = body_text(wrong_code).await;
    let body_wrong_recovery = body_text(wrong_recovery).await;
    assert_eq!(body_used, body_wrong_password);
    assert_eq!(body_used, body_wrong_code);
    assert_eq!(body_used, body_wrong_recovery);
    let get = send(&bare.router, request(Method::GET, "/login")).await;
    let post = send(&bare.router, login_request(PASSWORD, "111111", "/")).await;
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(post.status(), StatusCode::OK);
    assert_eq!(
        body_text(get).await,
        body_text(post).await,
        "the not-set-up page answers GET and POST alike"
    );
}

/// The response's headers as a sorted `name: value` list, the date left out: what a refusal's headers may differ in.
fn headers_without_date(response: &Response) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter(|(name, _)| *name != axum::http::header::DATE)
        .map(|(name, value)| {
            (
                name.to_string(),
                value.to_str().unwrap_or("<unreadable>").to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

/// 21b. The not-set-up page: GET and POST both answer 200 with
///     the sentence and the command, and no form at all.
#[tokio::test]
async fn without_a_login_the_page_says_so() {
    let bare = app_uninitialised().await;
    let get = body_text(send(&bare.router, request(Method::GET, "/login")).await).await;
    assert!(get.contains("The login is not set up yet."), "{get}");
    assert!(get.contains("letopis web init"), "{get}");
    assert!(!get.contains("<form"), "{get}");
    assert!(!get.contains("name=\"password\""), "{get}");
    let post = body_text(send(&bare.router, login_request(PASSWORD, "111111", "/")).await).await;
    assert_eq!(post, get, "the POST answers the same page");
}

/// 21c. The not-set-up POST counts nothing: no credentials row
///     is made, so there is no failure count to grow.
#[tokio::test]
async fn a_try_without_a_login_counts_nothing() {
    let bare = app_uninitialised().await;
    let response = send(&bare.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        bare.store
            .web_credentials()
            .await
            .expect("store read")
            .is_none(),
        "the attempt made no credentials row"
    );
}

/// 21d. With a login set up, the wrong password answers 401 and the fixed sentence. The refusal's fields: the password keeps the focus and points at the
///     message; no field carries `aria-invalid` — it would say which one was
///     wrong.
#[tokio::test]
async fn with_a_login_a_wrong_password_answers_as_before() {
    let app = app().await;
    let response = send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let text = body_text(response).await;
    assert!(text.contains("Wrong password or code."), "{text}");
    assert!(
        text.contains(
            "autocomplete=\"current-password\" autofocus aria-describedby=\"login-message\""
        ),
        "{text}"
    );
    assert!(!text.contains("aria-invalid"), "{text}");
}

/// 21e. A failed read of the login is the existing 503: the page
///     cannot tell set-up from not, so it answers the anonymous 503.
#[tokio::test]
async fn a_failed_read_of_the_login_is_the_503() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let repo = Arc::new(auth_support::FailingRepo::new(store.clone(), true));
    let service = Arc::new(
        AuthService::new(repo, Arc::new(auth_support::FixedSeed), clock.clone())
            .with_params(PasswordParams::for_tests()),
    );
    let app = parts(store, clock, service);
    let response = send(&app.router, request(Method::GET, "/login")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not available right now</h1>"), "{text}");
    assert!(!text.contains("<nav"), "{text}");
    // The error pages keep the corner word: the login
    // page dropped it, the stranger's error pages did not.
    assert!(text.contains("class=\"brand\""), "{text}");
}

/// A POST after the session ended: the middleware sends it to
/// `/login?ended=1` — only there, only for a request that is not GET or HEAD —
/// and the login page says what was not saved; the sentence stands for exactly
/// that query.
#[tokio::test]
async fn a_post_after_the_session_ended_says_nothing_was_saved() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    // The idle deadline (12 h) is past: the session is dead.
    app.clock.advance(SignedDuration::from_hours(13));
    let post = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", "x"), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(post.status(), StatusCode::SEE_OTHER);
    assert_eq!(post.headers()[LOCATION], "/login?ended=1");
    let page = body_text(send(&app.router, request(Method::GET, "/login?ended=1")).await).await;
    assert!(
        page.contains("You were logged out. What you typed was not saved."),
        "{page}"
    );
    // The sentence is a note, not an error.
    assert!(page.contains("msg-note"), "{page}");
    assert!(!page.contains("msg-error"), "{page}");
    // The sentence stands for exactly that query: without it, nothing — and
    // `ended=0` and an empty `ended=` show nothing either.
    let plain = body_text(send(&app.router, request(Method::GET, "/login")).await).await;
    assert!(!plain.contains("You were logged out"), "{plain}");
    for query in ["ended=0", "ended="] {
        let page = body_text(
            send(
                &app.router,
                request(Method::GET, &format!("/login?{query}")),
            )
            .await,
        )
        .await;
        assert!(!page.contains("You were logged out"), "{query}: {page}");
    }
}

/// The login form keeps its settled shape: the label
/// reads "6-digit code", the hint stands outside the label — tied by
/// `aria-describedby` — and the code field carries no `inputmode`: a phone
/// could not type a recovery code. The password's `autofocus` stands here for
/// the normal page; the refusal's field check (21d) carries it with the
/// message reference. the form's own `class="login-form"` stands too.
#[tokio::test]
async fn the_login_form_keeps_its_settled_shape() {
    let app = app().await;
    let text = body_text(send(&app.router, request(Method::GET, "/login")).await).await;
    assert!(text.contains("class=\"login-form\""), "{text}");
    assert!(text.contains(">6-digit code<input"), "{text}");
    assert!(
        text.contains("autocomplete=\"current-password\" autofocus"),
        "{text}"
    );
    assert!(
        text.contains("From your authenticator app, or a recovery code."),
        "{text}"
    );
    assert!(text.contains("aria-describedby=\"code-hint\""), "{text}");
    // The hint stands outside the label: the labels are all balanced before it.
    let before = text
        .split_once("<small class=\"hint\"")
        .map(|(before, _)| before.to_string())
        .unwrap_or_default();
    assert_eq!(
        before.matches("<label>").count(),
        before.matches("</label>").count(),
        "the hint stands outside the label"
    );
    assert!(!text.contains("inputmode"), "{text}");
}

/// The login card carries the brand mark and the name on one line above its
/// heading — on the form page and on the not-set-up
/// page alike — and the loose "Letopis" in the page's corner is gone from
/// them: the corner word stays on the error pages only.
#[tokio::test]
async fn the_login_card_carries_the_brand_mark_and_name() {
    let app = app().await;
    let page = body_text(send(&app.router, request(Method::GET, "/login")).await).await;
    assert!(page.contains("M8 6.5 V13.5 H13"), "{page}");
    let (_, after) = page
        .split_once("class=\"brand-line\">")
        .expect("the brand line stands in the card");
    let line: String = after
        .split_once("</p>")
        .map_or(String::new(), |(line, _)| line.to_string());
    assert!(
        line.contains("Letopis"),
        "the name stands beside the mark: {line}"
    );
    assert!(!page.contains("class=\"brand\""), "{page}");
    let bare = app_uninitialised().await;
    let page = body_text(send(&bare.router, request(Method::GET, "/login")).await).await;
    assert!(page.contains("M8 6.5 V13.5 H13"), "{page}");
    assert!(!page.contains("class=\"brand\""), "{page}");
}

/// 22. The refusal page never echoes the password or the code back.
#[tokio::test]
async fn the_refusal_page_never_echoes_the_password_or_code() {
    let app = app().await;
    let response = send(&app.router, login_request("SECRETPW", "999999", "/")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let text = body_text(response).await;
    assert!(!text.contains("SECRETPW"), "{text}");
    assert!(!text.contains("999999"), "{text}");
}

/// 23. A form that fails to parse is 400 "Bad request" — nothing else, no echo.
#[tokio::test]
async fn a_malformed_login_form_is_400_without_echo() {
    let app = app().await;
    let response = Request::builder()
        .method(Method::POST)
        .uri("/login")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("password=%FFzz"))
        .unwrap();
    let response = send(&app.router, response).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert_eq!(text, "Bad request");
}

/// 24. The sixth attempt is 429 with `Retry-After` and the lock message in the
///     owner's zone: the lock at 10:15 UTC reads 12:15 in
///     Sofia, the fake clock's zone.
#[tokio::test]
async fn the_sixth_attempt_is_429_with_retry_after() {
    let app = app().await;
    for _ in 0..5 {
        let response = send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let response = send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[RETRY_AFTER], "900");
    let text = body_text(response).await;
    assert!(
        text.contains("Too many tries. Try again at 12:15."),
        "{text}"
    );
}

/// The lock is told in the user's zone: the lock at 10:15 UTC
/// reads 12:15 in Sofia — the user's time, and no "UTC" in the sentence.
#[tokio::test]
async fn the_lock_is_told_in_the_owners_zone() {
    let app = app().await;
    for _ in 0..5 {
        send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
    }
    let response = send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let text = body_text(response).await;
    assert!(
        text.contains("Too many tries. Try again at 12:15."),
        "{text}"
    );
    assert!(!text.contains("UTC"), "{text}");
}

/// 25. A login with an existing valid cookie drops the old session: no fixation.
#[tokio::test]
async fn a_login_discards_the_old_session() {
    let app = app().await;
    let code = code_now(&app.clock);
    let first = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let old = session_cookie_value(&first).expect("the first login set a cookie");
    assert_eq!(
        send(&app.router, cookie_form(&old, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::OK
    );
    // The code of the next step: the login code was claimed by the first login.
    let next_code = code_at(seed().bytes(), step_of(app.clock.now().as_second()) + 1);
    let second = send(
        &app.router,
        login_request_with(&old, PASSWORD, &next_code, "/"),
    )
    .await;
    assert_eq!(second.status(), StatusCode::SEE_OTHER);
    assert!(session_cookie_value(&second).is_some());
    // The old token no longer authenticates.
    assert_eq!(
        send(&app.router, cookie_form(&old, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
}

/// 26. Logout needs the session's CSRF token: missing or wrong is 403 and the
///     session stays live; right is 303, the cookie cleared and the session dead.
#[tokio::test]
async fn logout_needs_the_csrf_token() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let csrf = app
        .service
        .authenticate(&token)
        .await
        .expect("auth")
        .expect("a live session")
        .csrf_token
        .clone();
    let missing = send(
        &app.router,
        cookie_form(&token, Method::POST, "/logout", ""),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        send(&app.router, cookie_form(&token, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::OK
    );
    // A wrong, non-empty token is refused like a missing one.
    let wrong = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/logout",
            &form_body(&[("csrf", "not-the-token")]),
        ),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        send(&app.router, cookie_form(&token, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::OK
    );
    let right = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/logout",
            &form_body(&[("csrf", &csrf)]),
        ),
    )
    .await;
    assert_eq!(right.status(), StatusCode::SEE_OTHER);
    assert_eq!(right.headers()[LOCATION], "/login");
    let cookie = right.headers()[SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.contains("__Host-letopis_session=; Max-Age=0"),
        "{cookie}"
    );
    assert_eq!(
        send(&app.router, cookie_form(&token, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
}

/// 27. An expired session (idle 13 h > 12 h) redirects and clears the cookie.
#[tokio::test]
async fn an_expired_session_redirects_and_clears_the_cookie() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    app.clock.advance(SignedDuration::from_hours(13));
    let response = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/login")
    );
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("Max-Age=0"), "{cookie}");
}

/// 28. A store failure on the session lookup is the 503 error page,
///     never a redirect loop: the session cannot be proved, so the shell has no
///     links.
#[tokio::test]
async fn a_store_failure_is_503_not_a_redirect_loop() {
    let app = failing_app().await;
    let response = send(
        &app.router,
        cookie_form(&"a".repeat(64), Method::GET, "/", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!response.headers().contains_key(LOCATION));
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not available right now</h1>"), "{text}");
    assert!(text.contains("Try again in a moment."), "{text}");
    assert!(!text.contains("<nav"), "{text}");
}

/// 29. The four security headers and `no-store` on the login page, a redirect,
///     a 403 and a 503.
#[tokio::test]
async fn every_response_has_the_security_headers_and_no_store() {
    let app = app().await;
    assert_security_headers(&send(&app.router, request(Method::GET, "/login")).await);
    assert_security_headers(&send(&app.router, request(Method::GET, "/")).await);
    let mut no_origin = request(Method::POST, "/healthz");
    no_origin
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    assert_security_headers(&send_bare(&app.router, no_origin).await);
    let failing = failing_app().await;
    assert_security_headers(
        &send(
            &failing.router,
            cookie_form(&"a".repeat(64), Method::GET, "/", ""),
        )
        .await,
    );
}

/// 30. The nav of a signed-in page carries the logout form with the session's
///     CSRF token in a hidden field.
#[tokio::test]
async fn the_nav_has_a_logout_form_with_the_csrf_token() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let csrf = app
        .service
        .authenticate(&token)
        .await
        .expect("auth")
        .expect("a live session")
        .csrf_token;
    let home = body_text(send(&app.router, cookie_form(&token, Method::GET, "/", "")).await).await;
    assert!(home.contains("action=\"/logout\""), "{home}");
    assert!(
        home.contains(&format!("name=\"csrf\" value=\"{csrf}\"")),
        "{home}"
    );
}

/// 31. A `next` with markup is rendered escaped: the raw `<script>` never
///     appears in the page.
#[tokio::test]
async fn the_login_page_escapes_the_next_value() {
    let app = app().await;
    let response = send(
        &app.router,
        request(
            Method::GET,
            "/login?next=%22%3E%3Cscript%3Ex%3C%2Fscript%3E",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(!text.contains("<script>x</script>"), "{text}");
}

/// 32. At most four logins in flight: a fifth, while the slots are held, is
///     429 with `Retry-After: 5`.
#[tokio::test]
async fn a_fifth_parallel_login_is_429_with_retry_after() {
    let app = app().await;
    let semaphore = app.state.logins().clone();
    let permits: Vec<_> = (0..4)
        .map(|_| semaphore.try_acquire().expect("a free slot"))
        .collect();
    let response = send(&app.router, login_request(PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[RETRY_AFTER], "5");
    drop(permits);
    let response = send(&app.router, login_request(PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// 32b. The busy 429 wears the login card with the sentence as a message: status and `Retry-After` as today, the card and
///      the message instead of plain text, and no read from the store.
#[tokio::test]
async fn a_busy_login_answers_the_card_with_the_message() {
    let app = app().await;
    let semaphore = app.state.logins().clone();
    let permits: Vec<_> = (0..4)
        .map(|_| semaphore.try_acquire().expect("a free slot"))
        .collect();
    let response = send(&app.router, login_request(PASSWORD, "111111", "/")).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[RETRY_AFTER], "5");
    let text = body_text(response).await;
    assert!(text.contains("Too many requests."), "{text}");
    assert!(text.contains("action=\"/login\""), "{text}");
    assert!(text.contains("msg-error"), "{text}");
    drop(permits);
}

/// 33. A dropped connection cannot skip `record_failure`: the detached login
///     runs to the end and the failure is recorded.
#[tokio::test]
async fn a_dropped_login_connection_still_records_the_failure() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    seed_credentials(&store, &clock).await;
    let repo = Arc::new(InjectedRepo::new(store.clone()).with_slow_credentials());
    let service = Arc::new(
        AuthService::new(repo, Arc::new(auth_support::FixedSeed), clock.clone())
            .with_params(PasswordParams::for_tests()),
    );
    let app = parts(store.clone(), clock, service);
    let handle = tokio::spawn(async move {
        send(&app.router, login_request(WRONG_PASSWORD, "111111", "/")).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    handle.abort(); // the connection drops mid-login
    tokio::time::sleep(Duration::from_millis(400)).await;
    let creds = store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row");
    assert_eq!(creds.failed, 1);
}

/// 34. A login body over the 16 KiB limit is 413 on the real route.
#[tokio::test]
async fn a_body_over_16_kib_is_413() {
    let app = app().await;
    let big = form_body(&[
        ("password", &"a".repeat(MAX_BODY + 1)),
        ("code", "1"),
        ("next", "/"),
    ]);
    let response = Request::builder()
        .method(Method::POST)
        .uri("/login")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(big))
        .unwrap();
    let response = send(&app.router, response).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// 35. A panicking login never leaks a permit: five panicking logins answer
///     503, then a working login on the same state answers — never 429.
#[tokio::test]
async fn a_panicking_login_never_leaks_a_permit() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    seed_credentials(&store, &clock).await;
    let service = Arc::new(
        AuthService::new(
            store.clone(),
            Arc::new(auth_http_support::FlakySeed::new(5)),
            clock.clone(),
        )
        .with_params(PasswordParams::for_tests()),
    );
    let app = parts(store, clock, service);
    // The panic surfaces as a JoinError: 503, and no slot is lost.
    for _ in 0..5 {
        let response = send(&app.router, login_request(PASSWORD, "111111", "/")).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    // The sixth login works on the same state: 303, never 429.
    let code = code_now(&app.clock);
    let response = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// 37. The editor's four routes (GET, POST and saved page,
///     sensitivity POST) are behind the session middleware like every other
///     page: each of them, without a cookie, redirects to the login page.
#[tokio::test]
async fn edit_routes_need_a_session() {
    let app = app().await;
    let edit: Vec<&(Method, &str)> = PROTECTED
        .iter()
        .filter(|(_, path)| {
            path.ends_with("/edit")
                || path.ends_with("/edit/saved")
                || path.ends_with("/sensitivity")
        })
        .collect();
    assert_eq!(edit.len(), 4, "the four edit routes are in the table");
    for (method, path) in edit {
        let response = send(&app.router, request(method.clone(), path)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{method} {path}");
        let location = response.headers()[LOCATION].to_str().unwrap();
        assert!(
            location.starts_with("/login"),
            "{method} {path}: {location}"
        );
    }
}

/// 38. The inbox's two routes (the page and the press route) are behind
///     the session middleware like every route that touches the user's data:
///     each, without a cookie, redirects to the login page.
#[tokio::test]
async fn inbox_routes_need_a_session() {
    let app = app().await;
    let inbox: Vec<&(Method, &str)> = PROTECTED
        .iter()
        .filter(|(_, path)| path.starts_with("/inbox"))
        .collect();
    assert_eq!(inbox.len(), 2, "the two inbox routes are in the table");
    for (method, path) in inbox {
        let response = send(&app.router, request(method.clone(), path)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{method} {path}");
        let location = response.headers()[LOCATION].to_str().unwrap();
        assert!(
            location.starts_with("/login"),
            "{method} {path}: {location}"
        );
    }
}

/// 36. A refused login — and a busy 429 — leave an existing session alive: only
///     a successful login drops the old session.
#[tokio::test]
async fn a_refused_login_leaves_the_old_session_alive() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let old = session_cookie_value(&login).expect("the login set a cookie");
    // A wrong password with the old cookie: 401, and the session lives.
    let refused = send(
        &app.router,
        login_request_with(&old, WRONG_PASSWORD, "111111", "/"),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app.router, cookie_form(&old, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::OK
    );
    // A busy 429 leaves it too.
    let semaphore = app.state.logins().clone();
    let permits: Vec<_> = (0..4)
        .map(|_| semaphore.try_acquire().expect("a free slot"))
        .collect();
    let busy = send(
        &app.router,
        login_request_with(&old, PASSWORD, "111111", "/"),
    )
    .await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(permits);
    assert_eq!(
        send(&app.router, cookie_form(&old, Method::GET, "/", ""))
            .await
            .status(),
        StatusCode::OK
    );
}

/// 39. The secrets and plugins pages answer 200 for a logged-in
///     session — the session middleware covers them like every other protected
///     route, and the redirect without one is the PROTECTED table's test 17.
#[tokio::test]
async fn secrets_and_plugins_answer_200_for_a_logged_in_session() {
    let app = app().await;
    let code = code_now(&app.clock);
    let login = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    for path in ["/secrets", "/plugins"] {
        let response = send(&app.router, cookie_form(&token, Method::GET, path, "")).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
}
