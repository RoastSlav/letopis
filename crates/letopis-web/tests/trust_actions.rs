//! The trust POST tests: the two row actions of the trust page —
//! `POST /trust/trust` and `POST /trust/untrust` — over the canned
//! [`FakeAdmin`]: the fresh step-up, the confirm field, the CSRF token, the
//! provider's shape, the port's words as flashes and their escaping.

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
use letopis_core::admin::{AdminReply, ProviderView};
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// A `POST` to `path` with the fields, the session cookie and the origin the
/// tests send through.
async fn post(app: &App, token: &str, csrf: &str, path: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, path, &form_body(&all)),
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

/// One canned provider view, as the trust page shows it.
fn view(name: &str, trusted: bool) -> ProviderView {
    ProviderView {
        name: name.to_string(),
        up: true,
        trusted,
        detail: None,
        local: false,
        host: Some("api.example.com".to_string()),
        model: Some("gpt-x".to_string()),
    }
}

/// The two routes, for the loops over "both".
const ROUTES: [&str; 2] = ["/trust/trust", "/trust/untrust"];

/// 1. A stale step-up (more than five minutes after the login) redirects both
///    routes to the step-up page and calls no port: the trust route comes back
///    to its own confirm page with the provider's name, the
///    untrust route to `/ai`.
#[tokio::test]
async fn a_stale_step_up_redirects_and_calls_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    for (path, next) in [
        (
            "/trust/trust",
            "/stepup?next=%2Ftrust%2Ftrust%3Fprovider%3Dcloud",
        ),
        ("/trust/untrust", "/stepup?next=%2Fai"),
    ] {
        let response = post(
            &app,
            &token,
            &csrf,
            path,
            &[("provider", "cloud"), ("confirm", "yes")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(response.headers()[LOCATION], next, "{path}");
    }
    assert_eq!(app.admin.trust_call_log().len(), 0, "no trust call");
    assert_eq!(app.admin.untrust_call_log().len(), 0, "no untrust call");
}

/// 2. Trust without the confirm field calls nothing: 303 to the trust question
///    page with the error flash "Nothing was changed: the question was not
///    answered.", shown red there.
#[tokio::test]
async fn trust_without_the_checkbox_calls_nothing_and_flashes_an_error() {
    let app = app().await;
    app.admin.set_providers(Ok(vec![view("cloud", false)]));
    let (token, csrf) = login(&app).await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/trust/trust",
        &[("provider", "cloud")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/trust/trust?provider=cloud");
    assert_eq!(
        response_flash(&response),
        Some("Nothing was changed: the question was not answered.".to_string())
    );
    assert_eq!(app.admin.trust_call_log().len(), 0, "no port call");
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("Nothing was changed: the question was not answered."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 3. A fresh step-up and the checkbox call the port once with `confirmed =
///    true` and flash the port's words ok on `/ai`.
#[tokio::test]
async fn trust_with_a_fresh_step_up_and_the_checkbox_calls_the_port_once_with_confirmed_true() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/trust/trust",
        &[("provider", "cloud"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/ai");
    assert_eq!(
        app.admin.trust_call_log(),
        vec![("cloud".to_string(), true)],
        "the port is called once, confirmed"
    );
    assert_eq!(response_flash(&response), Some("trusted".to_string()));
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
}

/// 4. Untrust with a fresh step-up calls the port once and flashes its words ok.
#[tokio::test]
async fn untrust_with_a_fresh_step_up_calls_the_port_once() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/trust/untrust",
        &[("provider", "cloud")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/ai");
    assert_eq!(app.admin.untrust_call_log(), vec!["cloud".to_string()]);
    assert_eq!(response_flash(&response), Some("untrusted".to_string()));
}

/// 5. A refusal is an error flash with the port's words, never altered.
#[tokio::test]
async fn a_refusal_is_an_error_flash_with_the_ports_words() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin
        .canned_trust_reply(AdminReply::Refused("no provider named x".into()));
    let response = post(
        &app,
        &token,
        &csrf,
        "/trust/trust",
        &[("provider", "x"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/ai");
    assert_eq!(
        response_flash(&response),
        Some("no provider named x".to_string())
    );
    assert_eq!(app.admin.trust_call_log().len(), 1);
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("no provider named x"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 6. A provider that is empty, missing or longer than 64 characters is 400 on
///    both routes, and no port is called.
#[tokio::test]
async fn a_bad_provider_value_is_400() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let long = "x".repeat(65);
    for path in ROUTES {
        for provider in [Some(""), Some(long.as_str()), None] {
            let fields: Vec<(&str, &str)> = match provider {
                Some(value) => vec![("provider", value), ("confirm", "yes")],
                None => vec![("confirm", "yes")],
            };
            let response = post(&app, &token, &csrf, path, &fields).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }
    assert_eq!(app.admin.trust_call_log().len(), 0, "no trust call");
    assert_eq!(app.admin.untrust_call_log().len(), 0, "no untrust call");
}

/// 7. Both routes need the CSRF token: missing is 403 and nothing is called.
#[tokio::test]
async fn both_routes_need_csrf_and_call_nothing_without_it() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for path in ROUTES {
        let response = send(
            &app.router,
            cookie_form(
                &token,
                Method::POST,
                path,
                &form_body(&[("provider", "cloud"), ("confirm", "yes")]),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(app.admin.trust_call_log().len(), 0, "no trust call");
    assert_eq!(app.admin.untrust_call_log().len(), 0, "no untrust call");
}

/// 8. A flash carrying a hostile provider name is escaped: the raw markup never
///    appears on the page it lands on, only its escaped text.
#[tokio::test]
async fn a_flash_with_a_hostile_provider_name_is_escaped() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin.canned_trust_reply(AdminReply::Refused(
        "no provider named <script>x</script>".into(),
    ));
    let response = post(
        &app,
        &token,
        &csrf,
        "/trust/trust",
        &[("provider", "<script>x</script>"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = follow_flash(&app, &token, response).await;
    assert!(!text.contains("<script>x</script>"), "{text}");
    assert!(
        text.contains("no provider named &lt;script&gt;x&lt;/script&gt;"),
        "{text}"
    );
}

/// 9. The page's actions: the untrusted provider's Trust… is the link
///    to its confirm page, the trusted one's the stop form to `/trust/untrust`.
#[tokio::test]
async fn the_page_forms_post_to_the_two_routes() {
    let app = app().await;
    app.admin
        .set_providers(Ok(vec![view("home", true), view("cloud", false)]));
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains(
            "<a class=\"btn btn-secondary\" href=\"/trust/trust?provider=cloud\">Trust<span class=\"visually-hidden\"> cloud</span>…</a>"
        ),
        "{page}"
    );
    assert!(page.contains("action=\"/trust/untrust\""), "{page}");
    assert!(!page.contains("name=\"confirm\""), "{page}");
}
