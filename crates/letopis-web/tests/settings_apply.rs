//! The settings apply tests: the panel's warning text and the
//! confirm page's question, the POST's guards — the fresh step-up, the confirm
//! field, the CSRF token — and the flashes of the apply's refusal.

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
use axum::http::header::{CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::AdminReply;
use letopis_web::pages::settings::apply::APPLY_WARNING;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// A `POST /settings/apply` with the fields, the session cookie and the origin
/// the tests send through.
async fn post_apply(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/settings/apply", &form_body(&all)),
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

/// 1. The quiet "Restart Letopis…" link stands in the settings index's heading
/// row (the blue apply button is gone), and the history page has no
/// apply link at all; the confirm page holds the warning text and the confirm
/// field.
#[tokio::test]
async fn the_panel_shows_the_warning_text_and_the_checkbox() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let index = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings", ""),
        )
        .await,
    )
    .await;
    assert!(
        index.contains("<a class=\"head-link\" href=\"/settings/apply\">Restart Letopis…</a>"),
        "{index}"
    );
    let history = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(
        !history.contains("/settings/apply"),
        "the history page has no apply link: {history}"
    );
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/apply", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains(APPLY_WARNING), "{text}");
    // The warning's own words on the page, not only the constant: the drain
    // promise is part of what the user is told (words).
    assert!(text.contains("for up to 10 minutes"), "{text}");
    assert!(text.contains("action=\"/settings/apply\""), "{text}");
    assert!(text.contains("name=\"confirm\" value=\"yes\""), "{text}");
    assert!(text.contains("Restart Letopis"), "{text}");
}

/// 2. A stale step-up (more than five minutes after the login) redirects to the
///    step-up page for the action's own confirm page and calls no port.
#[tokio::test]
async fn a_stale_step_up_redirects_to_stepup_and_does_not_call_the_port() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post_apply(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fsettings%2Fapply"
    );
    assert_eq!(app.admin.apply_call_log(), 0, "no port call");
}

/// 3. Without the confirm field nothing is called: 303 to the apply confirm
///    page with the error flash "Nothing was changed: the question was not
///    answered.", shown red there.
#[tokio::test]
async fn without_the_checkbox_nothing_is_called_and_an_error_flash_shows() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_apply(&app, &token, &csrf, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/apply");
    assert_eq!(
        response_flash(&response),
        Some("Nothing was changed: the question was not answered.".to_string())
    );
    assert_eq!(app.admin.apply_call_log(), 0, "no port call");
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

/// 4. A fresh step-up and the checkbox call the port once and redirect to the
///    restart wait page, carrying the apply's own mark as `from`:
///    the wait page then waits for a mark different from it.
#[tokio::test]
async fn a_fresh_step_up_and_the_checkbox_call_the_port_once_and_redirect_to_restarting() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = post_apply(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let mark = app.state.start_mark().expect("the state made a mark");
    assert_eq!(
        response.headers()[LOCATION].to_str().unwrap(),
        format!("/settings/restarting?from={mark}"),
        "the redirect carries the apply's own mark"
    );
    assert_eq!(app.admin.apply_call_log(), 1);
}

/// 5. A refused apply flashes the refusal on `/settings`, never altered.
#[tokio::test]
async fn a_refused_apply_flashes_the_refusal() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin
        .canned_apply_reply(AdminReply::Refused("the store said no".into()));
    let response = post_apply(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings");
    assert_eq!(
        response_flash(&response),
        Some("the store said no".to_string())
    );
    assert_eq!(app.admin.apply_call_log(), 1);
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("the store said no"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 6. Apply needs the CSRF token: missing is 403 and the port is not called.
#[tokio::test]
async fn apply_needs_csrf() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/settings/apply",
            &form_body(&[("confirm", "yes")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(app.admin.apply_call_log(), 0);
}

/// 7. The restart wait page loads the polling script and carries no inline
///    script: `src="/static/restart.js"`, the exact wait text.
#[tokio::test]
async fn the_restarting_page_loads_the_script_and_has_no_inline_script() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/restarting", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("<h1>Restarting</h1>"), "{text}");
    assert!(text.contains("src=\"/static/restart.js\""), "{text}");
    // No `<script>` with a body: the layout's script and the wait script are
    // both `src`-carrying tags, nothing between script tags.
    assert!(!text.contains("<script>"), "{text}");
    assert!(text.contains("Finishing running work…"), "{text}");
}

/// 7c. The wait page works without a script: the bar, the one
/// `role="status"` line with its state, the waited time outside the line, the
/// hidden give-up block and the `<noscript>` sentence with its Settings link
/// all stand server-rendered.
#[tokio::test]
async fn the_wait_page_works_without_a_script() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/restarting", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("<h1>Restarting</h1>"), "{text}");
    assert!(
        text.contains("<div id=\"restart-bar\" class=\"restart-bar\" aria-hidden=\"true\" hidden>"),
        "{text}"
    );
    assert!(
        text.contains("<p id=\"restart-wait\" role=\"status\""),
        "{text}"
    );
    assert!(text.contains("Finishing running work…"), "{text}");
    assert!(text.contains("id=\"restart-waited\" hidden"), "{text}");
    assert!(text.contains("id=\"restart-giveup\" hidden"), "{text}");
    assert!(text.contains("<noscript>"), "{text}");
    assert!(
        text.contains("Without JavaScript this page does not update by itself."),
        "{text}"
    );
    assert!(text.contains(">Go to Settings</a>"), "{text}");
    assert!(text.contains("src=\"/static/restart.js\""), "{text}");
    assert!(!text.contains("<script>"), "{text}");
}

/// 7b. The wait page carries the mark of the process that rendered it: the state's own mark in `data-start` on the status line.
#[tokio::test]
async fn the_wait_page_carries_the_running_mark() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/restarting", ""),
        )
        .await,
    )
    .await;
    let mark = app.state.start_mark().expect("the state made a mark");
    assert!(text.contains(&format!("data-start=\"{mark}\"")), "{text}");
}

/// 7d. The wait page takes a good `from`: the mark the
///    apply was made from, in `data-start`, whichever process renders it.
#[tokio::test]
async fn the_wait_page_takes_a_good_from() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let from = "0123456789abcdef0123456789abcdef";
    let text = body_text(
        send(
            &app.router,
            cookie_form(
                &token,
                Method::GET,
                &format!("/settings/restarting?from={from}"),
                "",
            ),
        )
        .await,
    )
    .await;
    assert_ne!(
        from,
        app.state.start_mark().unwrap(),
        "the test's mark differs"
    );
    assert!(text.contains(&format!("data-start=\"{from}\"")), "{text}");
}

/// 7e. A bad `from` stands nowhere in the page: the
///    running mark takes its place and the hostile text never reaches the html.
#[tokio::test]
async fn a_bad_from_stands_nowhere_in_the_page() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(
                &token,
                Method::GET,
                "/settings/restarting?from=%3Cscript%3Ealert(1)%3C/script%3E",
                "",
            ),
        )
        .await,
    )
    .await;
    let mark = app.state.start_mark().expect("the state made a mark");
    assert!(text.contains(&format!("data-start=\"{mark}\"")), "{text}");
    assert!(!text.contains("alert(1)"), "{text}");
    assert!(!text.contains("&lt;script&gt;"), "{text}");
    assert!(text.contains("href=\"/settings/restarting\""), "{text}");
}

/// 7f. "Look again" keeps the same `from`: the give-up
///    block's link carries the mark the page was rendered with.
#[tokio::test]
async fn look_again_keeps_the_from() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let from = "fedcba9876543210fedcba9876543210";
    let text = body_text(
        send(
            &app.router,
            cookie_form(
                &token,
                Method::GET,
                &format!("/settings/restarting?from={from}"),
                "",
            ),
        )
        .await,
    )
    .await;
    assert!(
        text.contains(&format!("href=\"/settings/restarting?from={from}\"")),
        "{text}"
    );
}

/// The restart script waits longer than the drain limit: `GIVE_UP_MS = 660000`
/// (the 10-minute limit plus one minute), so a hub that is still draining is never
/// called "not restarted" before the limit.
#[tokio::test]
async fn the_restart_script_waits_longer_than_the_drain_limit() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .uri("/static/restart.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_text(response).await;
    assert!(body.contains("GIVE_UP_MS = 660000"), "{body}");
}

/// 8. The static route serves the script as JavaScript: the body mentions the
///    health probe and the down flag.
#[tokio::test]
async fn the_static_route_serves_restart_js_as_javascript() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .uri("/static/restart.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
            || response.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("application/javascript"),
        "{:?}",
        response.headers()[CONTENT_TYPE]
    );
    let body = body_text(response).await;
    assert!(body.contains("/healthz"), "{body}");
    assert!(body.contains("seenDown"), "{body}");
}

/// The restart script's body, from the asset table.
fn restart_script() -> &'static str {
    let (_, _, body) = letopis_web::assets::ASSETS
        .iter()
        .find(|(name, _, _)| *name == "restart.js")
        .expect("restart.js is in the asset table");
    body
}

/// 9. The script is at most 80 lines (readable code, no
///    two statements squeezed on a line).
#[test]
fn the_script_is_at_most_80_lines() {
    assert!(
        restart_script().lines().count() <= 80,
        "{} lines",
        restart_script().lines().count()
    );
}

/// 9b. The script's states, one per poll: the down
///    state comes first and the finishing state last, so a poll never falls
///    through to it, and the status text is written only when it differs.
#[test]
fn the_restart_script_states_one_per_poll() {
    let body = restart_script();
    let down_at = body
        .find("if (down) return \"Restarting…\";")
        .expect("the down state");
    let done_at = body
        .find("if (done) return \"Back. Taking you to Settings.\";")
        .expect("the done state");
    let finish_at = body
        .find("return \"Finishing running work…\";")
        .expect("the finishing state");
    assert!(down_at < done_at && done_at < finish_at, "{body}");
    assert!(body.contains("if (wait.textContent !== text)"), "{body}");
}

/// 9c. A request that hangs stops nothing: the probe
///    fetch carries a 5 s timeout, and an abort lands in the catch, which
///    counts as down.
#[test]
fn the_restart_script_times_out_a_hanging_probe() {
    let body = restart_script();
    assert!(body.contains("signal: AbortSignal.timeout(5000)"), "{body}");
    assert!(body.contains("} catch {"), "{body}");
}

/// 9d. A new process without a header is never recognised: when the page has a mark but the answer has none, the old rule
///    holds — down once, then up.
#[test]
fn the_restart_script_falls_back_when_the_answer_has_no_header() {
    let body = restart_script();
    assert!(
        body.contains("header !== null ? header !== mark : seenDown"),
        "{body}"
    );
}

/// 9e. The script's parts that carry the behaviour:
///    the header's name, `dataset.start`, the abort signal, `location.replace`
///    and the four state texts.
#[test]
fn the_restart_script_carries_its_parts() {
    let body = restart_script();
    assert!(body.contains("x-letopis-start"), "{body}");
    assert!(body.contains("dataset.start"), "{body}");
    assert!(body.contains("AbortSignal.timeout"), "{body}");
    assert!(body.contains("location.replace"), "{body}");
    for state in [
        "Restarting…",
        "Finishing running work…",
        "Back. Taking you to Settings.",
        "Not back yet.",
    ] {
        assert!(body.contains(state), "{state} missing from the script");
    }
}

/// 9f. The script un-hides the three parts as they come:
///    the bar at the first poll, the waited time from 10 s up and the
///    give-up block at the limit.
#[test]
fn the_restart_script_unhides_its_three_parts() {
    let body = restart_script();
    assert!(body.contains("bar.hidden = false"), "{body}");
    assert!(body.contains("waited.hidden = false"), "{body}");
    assert!(body.contains("giveup.hidden = false"), "{body}");
}

/// 5. After the limit: the message names the log
///    command as `code` in its text, with the "Look again" and "Settings"
///    actions, and no "Waiting: 0 s" stands before the first 10 s.
#[tokio::test]
async fn the_give_up_message_names_the_log_command() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/restarting", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("The restart is taking longer than expected. Look at the log on the server:"),
        "{text}"
    );
    assert!(
        text.contains("<code>docker logs letopis-rs-hub</code>"),
        "{text}"
    );
    assert!(text.contains(">Look again</a>"), "{text}");
    assert!(
        text.contains("btn-quiet\" href=\"/settings\">Settings</a>"),
        "{text}"
    );
    assert!(!text.contains("Waiting: 0 s"), "{text}");
}

/// 5b. The script stops at the limit: the bar goes,
///    the status line says "Not back yet.", the time stops, and the waited
///    time reads "2 min 10 s" from 60 s up through one small function.
#[test]
fn the_restart_script_stops_at_the_limit() {
    let body = restart_script();
    assert!(body.contains("Not back yet."), "{body}");
    assert!(body.contains("bar.hidden = true"), "{body}");
    assert!(body.contains("function waitedText(seconds)"), "{body}");
    assert!(body.contains("min "), "{body}");
}
