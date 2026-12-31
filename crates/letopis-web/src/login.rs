//! The login pages and handlers: `GET /login`, `POST /login` and
//! `POST /logout`. The forms carry no secrets back to the page: a refusal shows
//! one fixed message, whatever the cause, and no password, code or token is ever
//! logged.

use std::sync::Arc;

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::http::header::{LOCATION, RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{Html, IntoResponse, Response};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use maud::html;
use serde::Deserialize;

use crate::auth::session::LoginError;
use crate::cookie::{clear_cookie, read_token, session_cookie};
use crate::csrf;
use crate::errors;
use crate::icons;
use crate::layout::{self, Ctx};
use crate::message::{Kind, Message};
use crate::session_mw::Current;
use crate::state::WebState;

/// The longest `next` value kept as a redirect target: 200 characters.
const MAX_NEXT_LEN: usize = 200;

/// How long a login refused while all slots are busy waits: 5 seconds.
const BUSY_RETRY_SECS: i64 = 5;

/// The fixed refusal message: the same bytes whatever the cause.
const WRONG: &str = "Wrong password or code.";

/// The fixed busy sentence: the same bytes whenever the slots are full.
const BUSY: &str = "Too many requests.";

/// The `?next=` value of the login page query, with the `ended=1` mark the
/// session middleware carries.
#[derive(Deserialize)]
pub struct NextQuery {
    /// The redirect target, validated by [`safe_next`] before it is rendered.
    next: Option<String>,
    /// The dead-session mark: the literal `1` and nothing else shows the
    /// logged-out sentence.
    ended: Option<String>,
}

/// The login form body. No `Debug`: it holds the password and the code.
#[derive(Deserialize)]
pub struct LoginForm {
    /// The user's password. Never echoed back.
    password: String,
    /// The TOTP or recovery code. Never echoed back.
    code: String,
    /// The redirect target, validated by [`safe_next`].
    next: String,
}

/// The logout form body: the CSRF token is optional here so a missing one is a
/// 403 from [`csrf::check`], not a 400 from the form.
#[derive(Deserialize)]
pub struct LogoutForm {
    /// The submitted CSRF token; missing or different is refused.
    csrf: Option<String>,
}

/// Whether `raw` may be used as a redirect target: it must start with a single
/// `/` (never `//`, which a browser reads as a protocol-relative host), hold no
/// backslash, only ASCII graphic characters (a tab or newline would let a
/// browser turn `/<TAB>/evil.test` into `//evil.test`), no percent-encoded CR,
/// LF or tab, and at most 200 characters. Anything else is `/`.
#[must_use]
pub fn safe_next(raw: &str) -> String {
    if raw.len() > MAX_NEXT_LEN {
        return "/".to_string();
    }
    let Some(rest) = raw.strip_prefix('/') else {
        return "/".to_string();
    };
    if rest.starts_with('/') || raw.contains('\\') {
        return "/".to_string();
    }
    if !raw.chars().all(|c| matches!(c, '\u{21}'..='\u{7e}')) {
        return "/".to_string();
    }
    let lowered = raw.to_ascii_lowercase();
    if lowered.contains("%0d") || lowered.contains("%0a") || lowered.contains("%09") {
        return "/".to_string();
    }
    raw.to_string()
}

/// A form that fails to parse: 400 with the plain page "Bad request" and nothing
/// else — the rejection text is never echoed, it can quote input. A body over
/// the limit keeps its own 413. Reused by the later web units.
pub fn form_or_400<T>(result: Result<Form<T>, FormRejection>) -> Result<T, Response> {
    match result {
        Ok(form) => Ok(form.0),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Err(StatusCode::PAYLOAD_TOO_LARGE.into_response())
        }
        Err(_) => Err((StatusCode::BAD_REQUEST, "Bad request").into_response()),
    }
}

/// `GET /login`: the login page. The cheap set-up read runs first:
/// a store failure is the anonymous 503, no credentials row the not-set-up
/// page, and the row's own the form — password, code or recovery code, and
/// the validated `next`. Anonymous context; 200.
pub async fn login_page(
    State(state): State<WebState>,
    Query(params): Query<NextQuery>,
) -> Response {
    match state.auth.is_set_up().await {
        Err(_) => return anonymous_unavailable(),
        Ok(false) => return not_set_up_page().into_response(),
        Ok(true) => {}
    }
    let ended = params.ended.as_deref() == Some("1");
    login_form(
        None,
        &safe_next(params.next.as_deref().unwrap_or("")),
        ended,
    )
    .into_response()
}

/// `POST /login`: check the password and the code. A login never keeps an old
/// session: a successful one drops the old cookie's session just before setting
/// the new cookie, so no fixation; a refused or busy login leaves the old
/// session alone. The login itself runs in a detached task, so a dropped
/// connection cannot skip `record_failure`; the concurrency is bounded to four
/// in flight (429 when busy). Never echoes the password or the code back. The
/// not-set-up state answers the not-set-up page for GET and POST
/// alike and counts nothing.
pub async fn do_login(
    State(state): State<WebState>,
    headers: HeaderMap,
    form: Result<Form<LoginForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    let Ok(permit) = state.logins().clone().try_acquire_owned() else {
        // the busy 429 wears the login card with the
        // sentence as a message — status and `Retry-After` as today, and no
        // read from the store.
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, BUSY_RETRY_SECS.to_string())],
            login_form(Some(BUSY), &safe_next(&form.next), false),
        )
            .into_response();
    };
    let auth = Arc::clone(&state.auth);
    let (password, code) = (form.password.clone(), form.code.clone());
    // The permit rides along in the detached task and is dropped when the task
    // ends — also on a panic or an abort — so a slot is never leaked.
    let handle = tokio::spawn(async move {
        let _permit = permit;
        auth.login(&password, &code).await
    });
    let result = match handle.await {
        Ok(result) => result,
        // The public login page: no session is known, so the shell has no links.
        Err(_) => return anonymous_unavailable(),
    };
    match result {
        Ok(issued) => {
            // A login never keeps an old session: no fixation. The old session
            // goes only now — a refused or busy login leaves it alone.
            if let Some(old) = read_token(&headers)
                && state.auth.logout(&old).await.is_err()
            {
                return anonymous_unavailable();
            }
            let mut response =
                (StatusCode::SEE_OTHER, [(LOCATION, safe_next(&form.next))]).into_response();
            if let Ok(value) = HeaderValue::from_str(&session_cookie(&issued.token)) {
                response.headers_mut().insert(SET_COOKIE, value);
            }
            response
        }
        Err(LoginError::Refused) => {
            // the not-set-up state answers the same page for GET and
            // POST and counts nothing — the cheap read tells the refusal's
            // page from the not-set-up page. A failed read keeps the refusal's
            // page: the attempt itself already answered.
            if state.auth.is_set_up().await.is_ok_and(|set_up| !set_up) {
                return not_set_up_page().into_response();
            }
            (
                StatusCode::UNAUTHORIZED,
                login_form(Some(WRONG), &safe_next(&form.next), false),
            )
                .into_response()
        }
        Err(LoginError::Locked { until }) => {
            let retry_after = retry_after_secs(state.deps.clock.now(), until);
            let message = locked_message(until, &state.deps.clock.time_zone());
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(RETRY_AFTER, retry_after.to_string())],
                login_form(Some(&message), &safe_next(&form.next), false),
            )
                .into_response()
        }
        Err(LoginError::Unavailable) => anonymous_unavailable(),
    }
}

/// `POST /logout`: the CSRF token must match the session's (missing or different
/// is 403 and nothing else happens); then the session is deleted and the cookie
/// cleared.
pub async fn logout(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<LogoutForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if state.auth.logout(&current.token).await.is_err() {
        return unavailable();
    }
    let mut response = (StatusCode::SEE_OTHER, [(LOCATION, "/login")]).into_response();
    if let Ok(value) = HeaderValue::from_str(&clear_cookie()) {
        response.headers_mut().insert(SET_COOKIE, value);
    }
    response
}

/// The login page with an optional fixed message: one
/// card on the shared surface — the brand mark and the name on one line, then
/// "Log in" — the logged-out sentence when the session ended mid-post, the
/// password field (the focus, it is empty again), the code field, the hint
/// outside its label and tied by `aria-describedby`, the validated `next`
/// hidden field and the submit. A refusal points the password at the message
/// and puts `aria-invalid` on nothing: it would say which factor was wrong.
fn login_form(message: Option<&str>, next: &str, ended: bool) -> Html<String> {
    let body = html! {
        section class="login-box" {
            p class="brand-line" {
                (icons::brand())
                "Letopis"
            }
            h1 { "Log in" }
            @if ended {
                (Message::new(
                    Kind::Note,
                    html! { "You were logged out. What you typed was not saved." },
                )
                .render())
            }
            @if let Some(message) = message {
                div id="login-message" {
                    (Message::new(Kind::Error, html! { (message) }).render())
                }
            }
            form method="post" action="/login" class="login-form" {
                label {
                    "Password"
                    @if message.is_some() {
                        input type="password" name="password" autocomplete="current-password"
                            autofocus aria-describedby="login-message";
                    } @else {
                        input type="password" name="password" autocomplete="current-password" autofocus;
                    }
                }
                label {
                    "6-digit code"
                    input name="code" autocomplete="one-time-code" maxlength="32"
                        aria-describedby="code-hint";
                }
                small class="hint" id="code-hint" { "From your authenticator app, or a recovery code." }
                input type="hidden" name="next" value=(next);
                button type="submit" class="btn btn-primary" { "Log in" }
            }
        }
    };
    let mut ctx = Ctx::anonymous();
    ctx.corner_brand = false;
    layout::page(&ctx, "Log in", None, body)
}

/// The not-set-up page: the sentence and the command to run on the
/// server, in the message component — no form at all, and nothing a stranger
/// did not already know: the page is served on the user's own network. 200,
/// for GET and POST alike; the POST counts nothing.
fn not_set_up_page() -> Html<String> {
    let body = html! {
        section class="login-box" {
            p class="brand-line" {
                (icons::brand())
                "Letopis"
            }
            h1 { "Log in" }
            (Message::new(
                Kind::Note,
                html! {
                    "The login is not set up yet. Run "
                    code { "letopis web init" }
                    " on the server."
                },
            )
            .render())
        }
    };
    let mut ctx = Ctx::anonymous();
    ctx.corner_brand = false;
    layout::page(&ctx, "Log in", None, body)
}

/// The 503 for a handler behind a live session whose store failed: plain text,
/// so the error layer renders it with the session's
/// menu — the user is logged in, the store is not. Shared with
/// [`crate::stepup`]: `logout`, `do_stepup` and `set_sensitive`. Nothing here
/// logs or echoes anything.
pub(crate) fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "The store is unavailable.").into_response()
}

/// The 503 for the public login page: the anonymous shell, since no session is
/// known there.
pub(crate) fn anonymous_unavailable() -> Response {
    errors::anonymous(StatusCode::SERVICE_UNAVAILABLE, None, None)
}

/// The lock's fixed message: the same bytes wherever a lock is reported (the
/// login's 429 and the step-up's). Shared with [`crate::stepup`]. The time is
/// the user's zone: "Too many tries. Try again at 14:05."
pub(crate) fn locked_message(until: Timestamp, tz: &TimeZone) -> String {
    format!("Too many tries. Try again at {}.", hh_mm(until, tz))
}

/// The `Retry-After` for a lock: the whole seconds until `until`, at least 1.
/// Shared with [`crate::stepup`].
pub(crate) fn retry_after_secs(now: Timestamp, until: Timestamp) -> i64 {
    let millis = i64::try_from(now.duration_until(until).as_millis()).unwrap_or(i64::MAX);
    ((millis.max(0) + 999) / 1000).max(1)
}

/// `HH:MM` in the user's zone `tz`, for the lock message.
fn hh_mm(at: Timestamp, tz: &TimeZone) -> String {
    at.to_zoned_datetime(tz.clone())
        .strftime("%H:%M")
        .to_string()
}
