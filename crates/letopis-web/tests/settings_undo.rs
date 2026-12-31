//! The settings undo tests: the POST's shape check, the CSRF check,
//! the step-up question the port answers first (a refusal flashes, a stale
//! step-up on a plugin-enable change redirects with no undo call, a fresh one
//! undoes), and the flashes of the undo's own answers.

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
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::AdminReply;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The full change id the tests post.
const FULL_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";

/// A `POST /settings/undo` with the fields, the session cookie and the origin
/// the tests send through.
async fn post_undo(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/settings/undo", &form_body(&all)),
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
        axum::http::HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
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

/// 1. Undo calls the port with the full id and flashes its text: 303 to the
///    history page, the id in the port's log, the `Done` text as an ok flash.
#[tokio::test]
async fn undo_calls_the_port_with_the_full_id_and_flashes_its_text() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin.canned_undo_reply(AdminReply::Done(
        "undid 00000001 (change 00000002). It takes effect after a restart.".into(),
    ));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(app.admin.undo_call_log(), vec![FULL_ID.to_string()]);
    assert_eq!(
        app.admin.stepup_call_log(),
        vec![FULL_ID.to_string()],
        "the step-up question comes first"
    );
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("undid 00000001 (change 00000002). It takes effect after a restart."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
}

/// 2. A refusal is an error flash with the port's words, never altered.
#[tokio::test]
async fn a_refusal_is_an_error_flash_with_the_ports_words() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin.canned_undo_reply(AdminReply::Refused(
        "section changed since; undo the newer change first".into(),
    ));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(
        response_flash(&response),
        Some("section changed since; undo the newer change first".to_string())
    );
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("section changed since; undo the newer change first"),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 3. A malformed change id is 400 and no call: `xyz`, `abc`, 40 characters and
///    `../x` never reach the port.
#[tokio::test]
async fn a_malformed_change_id_is_400_and_no_call() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let long = "a".repeat(40);
    for change in ["xyz", "abc", long.as_str(), "../x"] {
        let response = post_undo(&app, &token, &csrf, &[("change", change)]).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{change}");
    }
    assert_eq!(app.admin.undo_call_log().len(), 0);
    assert_eq!(app.admin.stepup_call_log().len(), 0);
}

/// 4. Undo needs the CSRF token: missing is 403 and the port is not called.
#[tokio::test]
async fn undo_needs_csrf() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/settings/undo",
            &form_body(&[("change", FULL_ID)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(app.admin.undo_call_log().len(), 0);
    assert_eq!(app.admin.stepup_call_log().len(), 0);
}

/// 5. An ordinary change needs no step-up: a stale session (past five minutes
///    after the login) still undoes.
#[tokio::test]
async fn undo_of_an_ordinary_change_does_not_need_step_up() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    app.admin.canned_stepup_answer(AdminReply::Done(false));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(app.admin.undo_call_log(), vec![FULL_ID.to_string()]);
}

/// 6. Undoing a plugin-enable change with a stale step-up redirects to the
///    step-up page and does not undo.
#[tokio::test]
async fn undoing_a_plugin_enabled_change_with_a_stale_step_up_redirects_and_does_not_undo() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    app.admin.canned_stepup_answer(AdminReply::Done(true));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fsettings%2Fhistory"
    );
    assert_eq!(app.admin.undo_call_log().len(), 0, "no undo call");
    assert_eq!(app.admin.stepup_call_log(), vec![FULL_ID.to_string()]);
}

/// 7. Undoing a plugin-enable change with a fresh step-up undoes it: the port is
///    called once with the full id and the ok flash shows.
#[tokio::test]
async fn undoing_a_plugin_enabled_change_with_a_fresh_step_up_undoes_it() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin.canned_stepup_answer(AdminReply::Done(true));
    app.admin
        .canned_undo_reply(AdminReply::Done("undid 00000001".into()));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(app.admin.undo_call_log(), vec![FULL_ID.to_string()]);
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("undid 00000001"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
}

/// 8. A stale session after more than five minutes needs the step-up again: the
///    login's step-up is gone, so a plugin-enable change redirects once more.
#[tokio::test]
async fn a_stale_session_after_more_than_5_minutes_needs_the_step_up_again() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    app.admin.canned_stepup_answer(AdminReply::Done(true));
    let response = post_undo(&app, &token, &csrf, &[("change", FULL_ID)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fsettings%2Fhistory"
    );
    assert_eq!(app.admin.undo_call_log().len(), 0, "no undo call");
}

/// 9. A refused step-up lookup flashes the refusal and does not undo: the
///    port's words reach the user as is.
#[tokio::test]
async fn a_refused_step_up_lookup_flashes_the_refusal_and_does_not_undo() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin
        .canned_stepup_answer(AdminReply::Refused("no change ends with deadbeef".into()));
    let response = post_undo(&app, &token, &csrf, &[("change", "deadbeef")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(
        response_flash(&response),
        Some("no change ends with deadbeef".to_string())
    );
    assert_eq!(app.admin.undo_call_log().len(), 0, "no undo call");
    assert_eq!(app.admin.stepup_call_log(), vec!["deadbeef".to_string()]);
}
