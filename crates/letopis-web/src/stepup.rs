//! The step-up and sensitive routes: `GET /stepup`, `POST /stepup`
//! and `POST /session/sensitive`, plus the two helpers the sensitive actions of
//! the later units call — [`stepup_redirect`] and [`stepped_up`]. The second
//! factor is re-proved over HTTP here; [`crate::auth::service::AuthService`]
//! holds the rules. No code, token or CSRF value is ever logged.

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::HeaderValue;
use axum::http::StatusCode;
use axum::http::header::{LOCATION, RETRY_AFTER, SET_COOKIE};
use axum::response::{Html, IntoResponse, Response};
use jiff::Timestamp;
use maud::html;
use serde::Deserialize;
use url::form_urlencoded::byte_serialize;

use crate::auth::session::LoginError;
use crate::cookie::session_cookie;
use crate::csrf;
use crate::layout::{self, Ctx};
use crate::login::{form_or_400, locked_message, retry_after_secs, safe_next, unavailable};
use crate::message::{Kind, Message};
use crate::session_mw::Current;
use crate::state::WebState;

/// The fixed refusal message: the same bytes whatever the cause.
const WRONG_CODE: &str = "Wrong code.";

/// The step-up's one table: the `next` path's known prefix decides
/// the goal's fixed words — "Then: …" on its own line, no name in them, never
/// anything built from `next` — and the Cancel address: a fixed GET page per
/// area, `/` for an unknown prefix, never a POST-only address. The prefix
/// decides; nothing from `next` is shown.
fn goal(next: &str) -> (Option<&'static str>, &'static str) {
    if next == "/ai" || next.starts_with("/ai/") || next == "/trust" || next.starts_with("/trust/")
    {
        (Some("trust an AI service"), "/ai")
    } else if next.starts_with("/clients") {
        (Some("change a client"), "/clients")
    } else if next.starts_with("/plugins") {
        (Some("approve or switch a plugin"), "/plugins")
    } else if next == "/settings/apply" {
        (Some("restart Letopis"), "/settings")
    } else if next.starts_with("/settings") {
        (Some("change a setting"), "/settings")
    } else {
        (None, "/")
    }
}

/// The `?next=` value of the step-up page query.
#[derive(Deserialize)]
pub struct StepupQuery {
    /// The redirect target, validated by [`safe_next`] before it is rendered.
    next: Option<String>,
}

/// The step-up form body. No `Debug`: it holds the code.
#[derive(Deserialize)]
pub struct StepupForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    csrf: Option<String>,
    /// The fresh TOTP code. Never echoed back.
    code: String,
    /// The redirect target, validated by [`safe_next`].
    next: String,
}

/// The sensitive toggle form body: the nav's switch posts here.
#[derive(Deserialize)]
pub struct SensitiveForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    csrf: Option<String>,
    /// `"1"` switches sensitive items on; anything else is off.
    on: String,
    /// The redirect target, validated by [`safe_next`].
    next: String,
}

/// `GET /stepup`: the step-up form — a fresh code, the hidden CSRF token and
/// the validated `next`. 200.
pub async fn stepup_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Query(params): Query<StepupQuery>,
) -> Response {
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/stepup");
    let next = safe_next(params.next.as_deref().unwrap_or("/"));
    stepup_form(&ctx, &current.view.csrf_token, None, false, &next).into_response()
}

/// `POST /stepup`: the CSRF check, then the second factor re-proved. A good
/// code rotates the session: `303` to `safe_next(next)` with the NEW cookie —
/// the old one dies at once. `Refused` is `401` with the form and the fixed
/// message; a lock in force is `429` with `Retry-After` and the login's
/// message; `Unavailable` is `503`. The session is never logged out here.
pub async fn do_stepup(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<StepupForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    match state.auth.step_up(&current.token, &form.code).await {
        Ok(issued) => {
            // The session is already rotated: a 303 without the new cookie
            // would strand the user with a dead session, so a cookie header
            // that cannot be built answers the shared 503 instead.
            let Ok(value) = HeaderValue::from_str(&session_cookie(&issued.token)) else {
                return unavailable();
            };
            let mut response =
                (StatusCode::SEE_OTHER, [(LOCATION, safe_next(&form.next))]).into_response();
            response.headers_mut().insert(SET_COOKIE, value);
            response
        }
        Err(LoginError::Refused) => {
            let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/stepup");
            (
                StatusCode::UNAUTHORIZED,
                stepup_form(
                    &ctx,
                    &current.view.csrf_token,
                    Some(WRONG_CODE),
                    true,
                    &safe_next(&form.next),
                ),
            )
                .into_response()
        }
        Err(LoginError::Locked { until }) => {
            let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/stepup");
            let retry_after = retry_after_secs(state.deps.clock.now(), until);
            let message = locked_message(until, &state.deps.clock.time_zone());
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(RETRY_AFTER, retry_after.to_string())],
                stepup_form(
                    &ctx,
                    &current.view.csrf_token,
                    Some(&message),
                    false,
                    &safe_next(&form.next),
                ),
            )
                .into_response()
        }
        Err(LoginError::Unavailable) => unavailable(),
    }
}

/// `POST /session/sensitive`: the CSRF check, then the session's switch flips
/// — `on` is `"1"`, anything else is off. `303` to `safe_next(next)`; the
/// cookie does not change. Per session: the switch never touches another one.
pub async fn set_sensitive(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<SensitiveForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    match state
        .auth
        .set_show_sensitive(&current.view.token_hash, form.on == "1")
        .await
    {
        Ok(_) => (StatusCode::SEE_OTHER, [(LOCATION, safe_next(&form.next))]).into_response(),
        // Behind a live session the switch has one failure mode: the store.
        // The others cannot happen here; they answer the same plain 503.
        Err(LoginError::Refused | LoginError::Locked { .. } | LoginError::Unavailable) => {
            unavailable()
        }
    }
}

/// `303` to the step-up page for `next`, percent-encoded: what a sensitive
/// action answers while the session is not stepped up. The later units
/// (settings apply, trust, bulk undo) call this.
#[must_use]
pub fn stepup_redirect(next: &str) -> Response {
    let encoded: String = byte_serialize(next.as_bytes()).collect();
    (
        StatusCode::SEE_OTHER,
        [(LOCATION, format!("/stepup?next={encoded}"))],
    )
        .into_response()
}

/// Whether `current`'s session is stepped up at `now`: fresh for five minutes
/// after a step-up or a TOTP login. The later units call this.
#[must_use]
pub fn stepped_up(current: &Current, now: Timestamp) -> bool {
    current.view.stepped_up(now)
}

/// The step-up page with an optional fixed message:
/// left aligned where the content of every other page begins; the heading
/// "Confirm it's you", the one sentence about the fresh code, the goal below
/// it on its own line — "Then: …" by the `next` path's prefix, nothing from
/// `next` itself — the note about waiting, the code field (label "Code"), the
/// hidden CSRF and `next` fields and the Confirm and Cancel buttons. The
/// refusal text never quotes the submitted code. the
/// code field takes the focus on every visit and, after a wrong code or a
/// lock, points at the message; `aria-invalid` stands for a wrong code only.
fn stepup_form(
    ctx: &Ctx,
    csrf: &str,
    message: Option<&str>,
    wrong_code: bool,
    next: &str,
) -> Html<String> {
    let (goal, cancel) = goal(next);
    // maud has no conditional attribute, so the field's states stand as whole
    // elements, like the edit form's.
    let control = match (message, wrong_code) {
        (Some(_), true) => html! {
            input name="code" inputmode="numeric" autocomplete="one-time-code" maxlength="32"
                autofocus aria-invalid="true" aria-describedby="stepup-message";
        },
        (Some(_), false) => html! {
            input name="code" inputmode="numeric" autocomplete="one-time-code" maxlength="32"
                autofocus aria-describedby="stepup-message";
        },
        (None, _) => html! {
            input name="code" inputmode="numeric" autocomplete="one-time-code" maxlength="32" autofocus;
        },
    };
    let body = html! {
        section class="stepup-box" {
            h1 { "Confirm it's you" }
            @if let Some(message) = message {
                div id="stepup-message" {
                    (Message::new(Kind::Error, html! { (message) }).render())
                }
            }
            p { "This change needs a fresh code from your authenticator app." }
            @if let Some(goal) = goal {
                p { (format!("Then: {goal}.")) }
            }
            p { "Just logged in? Wait for the next code." }
            form method="post" action="/stepup" {
                label {
                    "Code"
                    (control)
                }
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="next" value=(next);
                div class="confirm-actions" {
                    button type="submit" class="btn btn-primary" { "Confirm" }
                    a class="btn btn-quiet" href=(cancel) { "Cancel" }
                }
            }
        }
    };
    layout::page(ctx, "Confirm it's you", None, body)
}
