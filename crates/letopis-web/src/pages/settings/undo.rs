//! The settings undo handler: `POST /settings/undo` — one logged
//! settings change undone through the port, logged `by = "web"` on the hub. The
//! change id is checked structurally (`[0-9a-f-]{6,36}`, anything else 400)
//! before any call; the port is asked first whether the change would switch a
//! plugin's `enabled` ([`undo_needs_stepup`](letopis_core::ports::AdminPort::undo_needs_stepup)):
//! a refusal flashes the port's words (no undo call), `Done(true)` with a stale
//! step-up answers `stepup_redirect("/settings/history")` and no undo call
//! either. Otherwise `undo_setting`. Every answer is a `303` to
//! `/settings/history` with a flash: `Done` ok, `Refused` and a port failure
//! error ("Could not reach the settings store."). Handlers log the action and
//! the outcome kind only.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use letopis_core::admin::AdminReply;
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::login::form_or_400;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// The undo route. It lives in `protected` like every route that touches the
/// owner's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/settings/undo", post(undo_value))
}

/// The undo form body: the CSRF token and the change id.
#[derive(Deserialize)]
pub struct UndoForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The change to undo: the full 32-hex id or a suffix of at least 6 hex
    /// characters (the port also ignores dashes).
    pub change: Option<String>,
}

/// `POST /settings/undo`: CSRF first, then the change id's shape (400), then the
/// step-up question. `303` to `/settings/history` with the result as a flash.
pub async fn undo_value(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<UndoForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let change = form.change.as_deref().unwrap_or("");
    if !valid_change(change) {
        return bad_request();
    }
    match state.admin.undo_needs_stepup(change).await {
        Err(error) => {
            tracing::warn!(error = %error, "web: settings undo step-up lookup failed");
            return history_flash(FlashKind::Error, "Could not reach the settings store.");
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(outcome = "refused", "web: settings undo");
            return history_flash(FlashKind::Error, &text);
        }
        Ok(AdminReply::Done(true)) if !stepped_up(&current, state.deps.clock.now()) => {
            tracing::debug!(outcome = "step-up", "web: settings undo");
            return stepup_redirect("/settings/history");
        }
        Ok(AdminReply::Done(_)) => {}
    }
    match state.admin.undo_setting(change).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(outcome = "done", "web: settings undo");
            history_flash(FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(outcome = "refused", "web: settings undo");
            history_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(error = %error, "web: settings undo failed");
            history_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// The `303` to the history page with a flash.
fn history_flash(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/settings/history", kind, text)
}

/// The plain 400: a malformed change id. The form text is never echoed.
fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request").into_response()
}

/// Whether `change` is shaped like a change id: 6 to 36 characters of lowercase
/// hex and dashes, nothing else — the structural check; whether the id resolves
/// is the port's.
fn valid_change(change: &str) -> bool {
    (6..=36).contains(&change.len())
        && change
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f' | '-'))
}
