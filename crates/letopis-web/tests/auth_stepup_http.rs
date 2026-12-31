//! The step-up and sensitive-toggle HTTP tests: the step-up form,
//! the rotated cookie, the replayed code, the CSRF guards and the sensitive
//! switch (its words say the state). Reuses the shared `support` helpers.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod auth_support;
mod support;

use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, LOCATION, RETRY_AFTER, SET_COOKIE};
use jiff::SignedDuration;
use letopis_core::ports::Clock;
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::password::PasswordParams;
use letopis_web::auth::service::AuthService;
use letopis_web::auth::totp::{code_at, step_of};
use letopis_web::session_mw::Current;
use letopis_web::stepup::{stepped_up, stepup_redirect};
use url::form_urlencoded;

use auth_support::{FailingRepo, PASSWORD, code_now, seed};
use support::{
    App, app, body_text, cookie_form, form_body, login_request, send, session_cookie_value,
};

/// Log in over HTTP with the given code: the session cookie token and the
/// session's CSRF token.
async fn login_with(app: &App, code: &str) -> (String, String) {
    let login = send(&app.router, login_request(PASSWORD, code, "/")).await;
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let view = app
        .service
        .authenticate(&token)
        .await
        .expect("auth")
        .expect("a live session");
    (token, view.csrf_token)
}

/// Log in with the current code.
async fn logged_in(app: &App) -> (String, String) {
    login_with(app, &code_now(&app.clock)).await
}

/// A second login: the first claimed the current code's step, so this one
/// waits for the next 30-second code.
async fn logged_in_next(app: &App) -> (String, String) {
    app.clock.advance(SignedDuration::from_secs(30));
    login_with(
        app,
        &code_at(seed().bytes(), step_of(app.clock.now().as_second())),
    )
    .await
}

/// The session's `show_sensitive` switch, read through the service.
async fn show_sensitive(app: &App, token: &str) -> bool {
    app.service
        .authenticate(token)
        .await
        .expect("auth")
        .expect("a live session")
        .show_sensitive
}

/// 1. `GET /stepup` renders the form ('s words's
///    look): the heading "Confirm it's you", the sentence about the fresh
///    code, the goal below it, the note about waiting, the code field with
///    the label "Code", the session's hidden CSRF field and the validated
///    `next` — left aligned, where the content of every other page begins.
#[tokio::test]
async fn stepup_form_renders_with_the_csrf_field() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/stepup?next=/settings", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("action=\"/stepup\""), "{text}");
    assert!(
        text.contains("<title>Confirm it's you · Letopis</title>"),
        "{text}"
    );
    assert!(
        text.contains(&format!("name=\"csrf\" value=\"{csrf}\"")),
        "{text}"
    );
    assert!(text.contains("<label>Code<input"), "{text}");
    assert!(text.contains("Confirm it's you"), "{text}");
    assert!(text.contains("class=\"stepup-box\""), "{text}");
    assert!(
        text.contains("This change needs a fresh code from your authenticator app."),
        "{text}"
    );
    assert!(text.contains("Then: change a setting."), "{text}");
    assert!(
        text.contains("Just logged in? Wait for the next code."),
        "{text}"
    );
    assert!(text.contains("name=\"next\" value=\"/settings\""), "{text}");
    // the code field takes the focus on the first visit
    // too, and carries no `aria-invalid` and no message reference.
    assert!(
        text.contains("autocomplete=\"one-time-code\" maxlength=\"32\" autofocus"),
        "{text}"
    );
    assert!(!text.contains("aria-invalid"), "{text}");
    assert!(!text.contains("aria-describedby"), "{text}");
}

/// 1b. The step-up names only its known goals:
///     the goal's fixed words below the sentence — one table, no name in them,
///     nothing from `next` shown — and the Cancel address per area; an unknown
///     prefix shows no goal line and Cancels to `/`.
#[tokio::test]
async fn the_step_up_names_only_known_goals() {
    let app = app().await;
    let (token, _csrf) = logged_in(&app).await;
    let cases: &[(&str, &str, &str)] = &[
        ("/ai", "Then: trust an AI service.", "/ai"),
        (
            "/trust/trust?provider=homebox",
            "Then: trust an AI service.",
            "/ai",
        ),
        ("/clients/new", "Then: change a client.", "/clients"),
        (
            "/plugins/alpha/review",
            "Then: approve or switch a plugin.",
            "/plugins",
        ),
        ("/settings/apply", "Then: restart Letopis.", "/settings"),
        ("/settings/history", "Then: change a setting.", "/settings"),
    ];
    for (next, phrase, cancel) in cases {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("next", next)
            .finish();
        let response = send(
            &app.router,
            cookie_form(&token, Method::GET, &format!("/stepup?{query}"), ""),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let text = body_text(response).await;
        assert!(text.contains(phrase), "{next}: {text}");
        assert!(
            text.contains(&format!("href=\"{cancel}\">Cancel</a>")),
            "{next}: {text}"
        );
    }
    // Nothing from `next` is shown beyond the hidden field's own value: the
    // provider name in the trust case stands in the hidden field only.
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("next", "/trust/trust?provider=homebox")
        .finish();
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, &format!("/stepup?{query}"), ""),
        )
        .await,
    )
    .await;
    assert_eq!(text.matches("homebox").count(), 1, "{text}");
    // An unknown prefix: no goal line, and Cancel to `/`.
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/stepup?next=/inbox", ""),
        )
        .await,
    )
    .await;
    assert!(!text.contains("Then:"), "{text}");
    assert!(text.contains("href=\"/\">Cancel</a>"), "{text}");
}

/// 1c. A dashed code works once at step-up too: the strip runs
///     in `step_up` as it does in `login`, before `totp::verify`, which stays
///     unchanged.
#[tokio::test]
async fn a_dashed_code_works_once_at_stepup() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    // The login claimed the current code's step: wait for the next one.
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()));
    let dashed = format!("{}-{}", &code[..3], &code[3..]);
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", csrf.as_str()), ("code", &dashed), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let new_token = session_cookie_value(&response).expect("the step-up rotated the cookie");
    assert_ne!(new_token, token);
    // The same code again on the rotated session: the step is claimed, a replay.
    let new_csrf = app
        .service
        .authenticate(&new_token)
        .await
        .expect("auth")
        .expect("a live session")
        .csrf_token;
    let replay = send(
        &app.router,
        cookie_form(
            &new_token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", &new_csrf), ("code", &dashed), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
}

/// 2. A good step-up rotates the session: `303` to `next` with the NEW cookie;
///    the old cookie is dead at once, the new one works.
#[tokio::test]
async fn a_good_stepup_rotates_the_cookie() {
    let app = app().await;
    let (old_token, csrf) = logged_in(&app).await;
    // The login claimed the current code's step: wait for the next one.
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()));
    let response = send(
        &app.router,
        cookie_form(
            &old_token,
            Method::POST,
            "/stepup",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("code", code.as_str()),
                ("next", "/settings"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings");
    let new_token = session_cookie_value(&response).expect("the step-up rotated the cookie");
    assert_ne!(new_token, old_token);
    let dead = send(&app.router, cookie_form(&old_token, Method::GET, "/", "")).await;
    assert_eq!(dead.status(), StatusCode::SEE_OTHER);
    let alive = send(&app.router, cookie_form(&new_token, Method::GET, "/", "")).await;
    assert_eq!(alive.status(), StatusCode::OK);
}

/// 3. The code the login already used is a replay: `401` with the form and the
///    fixed message, and no rotation (no new cookie). after a wrong code the field takes the focus, carries `aria-invalid` and
///    points at the message.
#[tokio::test]
async fn a_replayed_code_fails_stepup_with_401() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    let code = code_now(&app.clock);
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/stepup",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("code", code.as_str()),
                ("next", "/"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!response.headers().contains_key(SET_COOKIE));
    let text = body_text(response).await;
    assert!(text.contains("Wrong code."), "{text}");
    assert!(
        text.contains(
            "maxlength=\"32\" autofocus aria-invalid=\"true\" aria-describedby=\"stepup-message\""
        ),
        "{text}"
    );
}

/// 4. A wrong CSRF token is a `403`: no rotation, and the session still works.
#[tokio::test]
async fn stepup_needs_csrf() {
    let app = app().await;
    let (token, _csrf) = logged_in(&app).await;
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", "wrong"), ("code", code.as_str()), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!response.headers().contains_key(SET_COOKIE));
    let alive = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(alive.status(), StatusCode::OK);
}

/// 5. The toggle flips `show_sensitive` for the requesting session only; the
///    default is off, and anything but `"1"` is off.
#[tokio::test]
async fn the_toggle_flips_show_sensitive_for_this_session_only() {
    let app = app().await;
    let (token_a, csrf_a) = logged_in(&app).await;
    let (token_b, _csrf_b) = logged_in_next(&app).await;
    assert_ne!(token_a, token_b);
    assert!(!show_sensitive(&app, &token_a).await);
    assert!(!show_sensitive(&app, &token_b).await);
    let on = send(
        &app.router,
        cookie_form(
            &token_a,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf_a.as_str()), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    assert_eq!(on.headers()[LOCATION], "/");
    assert!(show_sensitive(&app, &token_a).await);
    assert!(!show_sensitive(&app, &token_b).await);
    let off = send(
        &app.router,
        cookie_form(
            &token_a,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf_a.as_str()), ("on", "0"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(off.status(), StatusCode::SEE_OTHER);
    assert!(!show_sensitive(&app, &token_a).await);
}

/// 6. The toggle needs a session (no cookie: the middleware sends it to the
///    login page) and a CSRF token (wrong: 403, nothing flips).
#[tokio::test]
async fn the_toggle_needs_csrf_and_a_session() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    let anonymous = send(
        &app.router,
        Request::builder()
            .method(Method::POST)
            .uri("/session/sensitive")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form_body(&[
                ("csrf", csrf.as_str()),
                ("on", "1"),
                ("next", "/"),
            ])))
            .unwrap(),
    )
    .await;
    assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);
    assert_eq!(anonymous.headers()[LOCATION], "/login");
    let refused = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", "wrong"), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(!show_sensitive(&app, &token).await);
}

/// 6b. A wrong CSRF token with a live session is the 403 error page with the
///     menu: the user is logged in, the form is
///     not — and no posted value is on the page.
#[tokio::test]
async fn a_wrong_csrf_on_a_live_session_is_403_with_the_menu() {
    let app = app().await;
    let (token, _csrf) = logged_in(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[
                ("csrf", "wrong"),
                ("on", "1"),
                ("next", "/"),
                ("extra", "SECRETMARKER"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not allowed</h1>"), "{text}");
    assert!(
        text.contains("This form is out of date. Go back, reload the page and try again."),
        "{text}"
    );
    assert!(text.contains("action=\"/logout\""), "{text}");
    assert!(!text.contains("SECRETMARKER"), "{text}");
}

/// The app over a repo whose `set_web_show_sensitive` fails: the store is down
/// for the sensitive switch alone.
async fn toggle_failing_app() -> App {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    support::seed_credentials(&store, &clock).await;
    let repo = Arc::new(FailingRepo::new(store.clone(), false).with_fail_sensitive());
    let service = Arc::new(
        AuthService::new(repo, Arc::new(auth_support::FixedSeed), clock.clone())
            .with_params(PasswordParams::for_tests()),
    );
    support::parts(store, clock, service)
}

/// 6c. A store failure on the sensitive switch is the 503 error page with the
///     menu: the user is logged in.
#[tokio::test]
async fn a_store_failure_on_the_toggle_is_503_with_the_menu() {
    let app = toggle_failing_app().await;
    let (token, csrf) = logged_in(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not available right now</h1>"), "{text}");
    assert!(text.contains("Try again in a moment."), "{text}");
    assert!(text.contains("action=\"/logout\""), "{text}");
}

/// 7. The nav shows the toggle's current state and the Log out form, both with
///    the session's CSRF token; flipping shows the other state.
#[tokio::test]
async fn the_nav_shows_the_toggle_state_and_a_logout_form() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    let home = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(home.status(), StatusCode::OK);
    let text = body_text(home).await;
    assert!(text.contains("action=\"/logout\""), "{text}");
    assert!(text.contains("action=\"/session/sensitive\""), "{text}");
    assert_eq!(
        text.matches(&format!("name=\"csrf\" value=\"{csrf}\""))
            .count(),
        2,
        "{text}"
    );
    // Off by default: the button shows the state, the hidden field the flip.
    // the state is its own span, the name "Sensitive" beside it.
    assert!(text.contains("nav-sensitive-state\">hidden"), "{text}");
    assert!(text.contains("name=\"on\" value=\"1\""), "{text}");
    assert!(text.contains("name=\"next\" value=\"/\""), "{text}");
    let flip = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf.as_str()), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(flip.status(), StatusCode::SEE_OTHER);
    let home = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    let text = body_text(home).await;
    assert!(text.contains("nav-sensitive-state\">shown"), "{text}");
    assert!(text.contains("name=\"on\" value=\"0\""), "{text}");
}

/// 7b. The switch says its state in words (split): the
///     name "Sensitive" and the state's own span — "hidden" while the switch
///     is off, "shown" while it is on — the eye icon inside the button and the
///     shown state's own class, so an open state is never carried by colour
///     alone.
#[tokio::test]
async fn the_switch_says_its_state_in_words() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    let home = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    let text = body_text(home).await;
    let switch = text
        .split_once("nav-sensitive")
        .map(|(_, rest)| {
            rest.split_once("</button>")
                .map_or("", |(inside, _)| inside)
        })
        .unwrap_or("");
    assert!(switch.contains(">Sensitive</span>"), "{text}");
    assert!(switch.contains(">hidden</span>"), "{text}");
    assert!(!switch.contains(">shown</span>"), "{text}");
    assert!(switch.contains("<svg"), "{text}");
    assert!(
        switch.contains("M3.25 3.25 L16.75 16.75"),
        "the hidden switch wears the crossed-out eye: {text}"
    );
    assert!(!switch.contains("is-on"), "{text}");
    let flip = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf.as_str()), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(flip.status(), StatusCode::SEE_OTHER);
    let home = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    let text = body_text(home).await;
    let switch = text
        .split_once("nav-sensitive is-on")
        .map(|(_, rest)| {
            rest.split_once("</button>")
                .map_or("", |(inside, _)| inside)
        })
        .unwrap_or("");
    assert!(switch.contains(">Sensitive</span>"), "{text}");
    assert!(switch.contains(">shown</span>"), "{text}");
    assert!(!switch.contains(">hidden</span>"), "{text}");
    assert!(switch.contains("<svg"), "{text}");
    assert!(
        switch.contains("C5 6.25"),
        "the shown switch wears the open eye: {text}"
    );
    assert!(
        !switch.contains("M3.25 3.25 L16.75 16.75"),
        "the shown switch wears no line through it: {text}"
    );
}

/// 8. An injected `next` never reaches the page raw: it is rendered escaped
///    (or refused by `safe_next`), either way the raw script tag is absent.
#[tokio::test]
async fn the_stepup_form_escapes_the_next_value() {
    let app = app().await;
    let (token, _csrf) = logged_in(&app).await;
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("next", "/\"><script>x</script>")
        .finish();
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/stepup?{query}"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(!text.contains("<script>"), "{text}");
    assert!(text.contains("&lt;script&gt;"), "{text}");
}

/// 9. The helpers: the step-up is fresh for five minutes (true at +4:59, false
///    at +5:00) and `stepup_redirect` points at the percent-encoded `next`.
#[tokio::test]
async fn stepup_helpers_say_fresh_for_5_minutes() {
    let app = app().await;
    let (token, _csrf) = logged_in(&app).await;
    let login_at = app.clock.now();
    let view = app
        .service
        .authenticate(&token)
        .await
        .expect("auth")
        .expect("a live session");
    let current = Current {
        view,
        token: token.clone(),
        flash: None,
        waiting: None,
        pending: None,
    };
    assert!(stepped_up(
        &current,
        login_at + SignedDuration::from_secs(299)
    ));
    assert!(!stepped_up(
        &current,
        login_at + SignedDuration::from_secs(300)
    ));
    let response = stepup_redirect("/settings");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/stepup?next=%2Fsettings");
}

/// The fixed message of a 401/429 form page: the text between the message
/// component's text box tags, `None` when the page carries no message.
fn error_message(text: &str) -> Option<String> {
    let rest = text.split_once("<div class=\"msg-text\">")?.1;
    Some(rest.split_once("</div>")?.0.to_string())
}

/// 10. The lock in force: `POST /stepup` is `429` with
///     `Retry-After` at least 1 and the login's lock message, and the session
///     cookie is unchanged — the lock outranks a good, fresh code. The field takes the focus and points at the message
///     with no `aria-invalid`, and the lock's time reads in the user's zone.
#[tokio::test]
async fn a_locked_stepup_is_429_like_login() {
    let app = app().await;
    let (token, csrf) = logged_in(&app).await;
    // Five wrong logins engage the persisted lock (the login's throttle).
    for _ in 0..5 {
        let response = send(&app.router, login_request("SECRETPW", "111111", "/")).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    // The login's lock, for the message comparison.
    let locked_login = send(&app.router, login_request("SECRETPW", "111111", "/")).await;
    assert_eq!(locked_login.status(), StatusCode::TOO_MANY_REQUESTS);
    let login_message =
        error_message(&body_text(locked_login).await).expect("the login's lock message");
    // A fresh code (the login's was claimed): the lock answers before any code
    // is checked.
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/stepup",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("code", code.as_str()),
                ("next", "/"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: i64 = response.headers()[RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(retry_after >= 1, "Retry-After {retry_after}");
    assert!(!response.headers().contains_key(SET_COOKIE));
    let text = body_text(response).await;
    assert_eq!(error_message(&text), Some(login_message));
    // a lock points the field at the message and takes
    // the focus; `aria-invalid` is a wrong code's alone.
    assert!(
        text.contains("maxlength=\"32\" autofocus aria-describedby=\"stepup-message\""),
        "{text}"
    );
    assert!(!text.contains("aria-invalid"), "{text}");
    // the lock's time reads in the user's zone — 10:15
    // UTC is 12:15 in Sofia, the fake clock's zone.
    assert!(
        text.contains("Too many tries. Try again at 12:15."),
        "{text}"
    );
    // The session cookie is unchanged: the same token still authenticates.
    let alive = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(alive.status(), StatusCode::OK);
}
