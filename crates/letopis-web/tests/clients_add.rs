//! The add POST tests: `POST /clients/add`
//! over the canned [`FakeAdmin`] — the fresh step-up to `/clients/new`, the
//! name, the trusted checkbox, the question page of a trusted add without the
//! confirm, the scope values, the one-time token page (the field, the hidden
//! Copy button, "I have copied it") and its `Cache-Control: no-store`, the
//! refusal flashes and the CSRF token. The token-is-shown-once log test lives
//! alone in `clients_add_log.rs`.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::{AdminReply, NewClientToken};
use letopis_core::api_client::Scope;
use support::{App, FAKE_CLIENT_TOKEN, app, body_text, cookie_form, form_body, login, send};

/// A `POST /clients/add` with the fields and the session's CSRF token first.
async fn post_add(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/clients/add", &form_body(&all)),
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
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    let flash = letopis_web::flash::read(&headers)?;
    Some(flash.text)
}

/// 1. A stale step-up (more than five minutes after the login) redirects to
///    the step-up page for `/clients/new` (the add page sends to the
///    step-up first) and calls nothing.
#[tokio::test]
async fn a_stale_step_up_redirects_and_calls_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fclients%2Fnew"
    );
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 2. A fresh step-up adds and shows the token once: 200 (not
///    a redirect), the token in the read-only field's value — the one attribute
///    it rides — the warn message, `Cache-Control: no-store`, and the fake
///    received exactly the posted name, trusted flag and scope set.
#[tokio::test]
async fn a_fresh_step_up_adds_and_shows_the_token_once() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "read"), ("scope", "write")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
    let body = body_text(response).await;
    assert!(
        body.contains(&format!("value=\"{FAKE_CLIENT_TOKEN}\"")),
        "{body}"
    );
    assert!(body.contains("readonly"), "{body}");
    assert!(body.contains("autocomplete=\"off\""), "{body}");
    assert!(
        body.contains("Copy it now. It is shown only this once."),
        "{body}"
    );
    assert!(body.contains("Client hermes added"), "{body}");
    // The trusted form: the same route with both boxes answered — the second
    // consent now rides the question page, so the POST carries confirm=yes.
    let trusted = post_add(
        &app,
        &token,
        &csrf,
        &[
            ("name", "hermes"),
            ("trusted", "yes"),
            ("confirm", "yes"),
            ("scope", "read"),
        ],
    )
    .await;
    assert_eq!(trusted.status(), StatusCode::OK);
    assert!(
        body_text(trusted)
            .await
            .contains(&format!("value=\"{FAKE_CLIENT_TOKEN}\"")),
        "the trusted add shows the token too"
    );
    assert_eq!(
        app.admin.add_client_call_log(),
        vec![
            ("hermes".to_string(), false, vec![Scope::Read, Scope::Write]),
            ("hermes".to_string(), true, vec![Scope::Read]),
        ],
        "the fake received exactly what was posted"
    );
}

/// 3. A bad name calls nothing and flashes the validation text on the add
///    page: the name is checked locally with `ApiClient::validate_name`
///    and every refusal lands on `/clients/new`.
#[tokio::test]
async fn a_bad_name_calls_nothing_and_flashes_the_validation_text() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let long = "a".repeat(41);
    for name in ["", "Hermes", "a b", long.as_str()] {
        let response = post_add(&app, &token, &csrf, &[("name", name), ("scope", "read")]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{name}");
        assert_eq!(response.headers()[LOCATION], "/clients/new", "{name}");
        let flash = response_flash(&response).unwrap_or_default();
        assert!(flash.starts_with("invalid client name:"), "{name}: {flash}");
    }
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 4. a trusted add without the confirm calls nothing and answers the
///    question page — the name and BOTH posted scopes ride as hidden fields
///    (the second consent repeats what was posted, not
///    one), with `confirm=yes` and the button "Add and let it see sensitive
///    items". The "calls nothing" assert stands as it did.
#[tokio::test]
async fn trusted_without_confirm_calls_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[
            ("name", "hermes"),
            ("trusted", "yes"),
            ("scope", "read"),
            ("scope", "write"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;
    assert!(body.contains("<h1>Add hermes?</h1>"), "{body}");
    assert!(body.contains("name=\"name\" value=\"hermes\""), "{body}");
    assert!(body.contains("name=\"trusted\" value=\"yes\""), "{body}");
    assert!(body.contains("name=\"scope\" value=\"read\""), "{body}");
    assert!(body.contains("name=\"scope\" value=\"write\""), "{body}");
    assert!(body.contains("name=\"confirm\" value=\"yes\""), "{body}");
    assert!(
        body.contains(">Add and let it see sensitive items</button>"),
        "{body}"
    );
    assert!(
        body.contains("<a class=\"btn btn-quiet\" href=\"/clients/new\">Cancel</a>"),
        "{body}"
    );
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 5. No scope ticked calls nothing: the error flash says a client needs at
///    least one scope, on the add page.
#[tokio::test]
async fn no_scope_calls_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_add(&app, &token, &csrf, &[("name", "hermes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/new");
    assert_eq!(
        response_flash(&response),
        Some("a client needs at least one scope".to_string())
    );
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 6. A scope value that is not `Scope::from_str`-valid is 400 and calls
///    nothing.
#[tokio::test]
async fn an_unknown_scope_value_is_400() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "admin")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 7. A taken name is a refusal: the error flash carries the port's words and
///    the call happened.
#[tokio::test]
async fn a_taken_name_flashes_the_refusal() {
    let app = app().await;
    app.admin.canned_add_client_reply(AdminReply::Refused(
        "a client named hermes already exists".into(),
    ));
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/new");
    assert_eq!(
        response_flash(&response),
        Some("a client named hermes already exists".to_string())
    );
    assert_eq!(
        app.admin.add_client_call_log().len(),
        1,
        "the call happened"
    );
}

/// 8. The add POST needs the CSRF token: missing is 403 and nothing is called.
#[tokio::test]
async fn add_needs_csrf_and_calls_nothing_without_it() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/clients/add",
            &form_body(&[("name", "hermes"), ("scope", "read")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
}

/// 9. A hostile name in the success page is escaped: the page shows the port's
///    reply's name as text, never as markup.
#[tokio::test]
async fn a_hostile_name_in_the_success_page_is_escaped() {
    let app = app().await;
    app.admin
        .canned_add_client_reply(AdminReply::Done(NewClientToken::new(
            "<script>alert(1)</script>",
            FAKE_CLIENT_TOKEN,
        )));
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;
    assert!(!body.contains("<script>alert(1)</script>"), "{body}");
    assert!(
        body.contains("Client &lt;script&gt;alert(1)&lt;/script&gt; added"),
        "{body}"
    );
}

/// 10. the token page works without a script — the token rides
///     in the read-only field's value, once; the Copy button is hidden in the
///     html (the script shows it only when the clipboard exists); "I have
///     copied it" is a plain link to the client's page; the page's own script
///     comes from `/static` and nothing stands inline (the CSP's
///     `default-src 'self'` stands).
#[tokio::test]
async fn the_token_page_works_without_a_script() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_add(
        &app,
        &token,
        &csrf,
        &[("name", "hermes"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;
    // The token: the field's value, exactly once; readonly; autocomplete off.
    assert_eq!(body.matches(FAKE_CLIENT_TOKEN).count(), 1, "{body}");
    assert!(body.contains("readonly"), "{body}");
    assert!(body.contains("autocomplete=\"off\""), "{body}");
    // the visible label points at the field, and the
    // heading names the client.
    assert!(
        body.contains("<label for=\"token-field\">Token</label>"),
        "{body}"
    );
    assert!(body.contains("<h1>Client hermes added</h1>"), "{body}");
    // The Copy button: hidden in the html, shown only by the script.
    assert!(
        body.contains("<button type=\"button\" class=\"btn btn-secondary\" hidden aria-live=\"polite\" data-copy-token>Copy</button>"),
        "{body}"
    );
    // The way on: a plain link to the client's page.
    assert!(
        body.contains(
            "<a class=\"btn btn-primary\" href=\"/clients/c/hermes\">I have copied it</a>"
        ),
        "{body}"
    );
    // The script is the page's own, from `/static`; nothing inline.
    assert!(
        body.contains("<script src=\"/static/clipboard.js\"></script>"),
        "{body}"
    );
    assert!(!body.contains("<script>"), "{body}");
    assert!(!body.contains("style=\""), "{body}");
}

/// 11. a stale code on `GET /clients/new` — the add page
///     itself, not only its POST — is the `303` to the step-up page for
///     `/clients/new`, written out.
#[tokio::test]
async fn a_stale_code_on_get_new_redirects_to_step_up() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/clients/new", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fclients%2Fnew"
    );
}

/// 12. the static route serves `/static/clipboard.js` —
///     200, a JavaScript content type, the name in `ASSETS` — and its source
///     holds no `Storage`, `fetch`, `XMLHttpRequest`, `sendBeacon` or `cookie`:
///     the token leaves only through the clipboard API.
#[tokio::test]
async fn the_static_route_serves_clipboard_js_and_its_source_is_quiet() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .method(Method::GET)
            .uri("/static/clipboard.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/javascript");
    assert!(
        letopis_web::assets::ASSETS
            .iter()
            .any(|(asset, _, _)| *asset == "clipboard.js"),
        "clipboard.js is in ASSETS"
    );
    let source = body_text(response).await;
    for word in ["Storage", "fetch", "XMLHttpRequest", "sendBeacon", "cookie"] {
        assert!(!source.contains(word), "the source holds no {word}");
    }
}
