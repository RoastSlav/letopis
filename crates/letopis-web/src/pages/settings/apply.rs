//! The settings apply: `GET /settings/apply` — the
//! confirm page that asks before the restart, with the whole [`APPLY_WARNING`] —
//! `POST /settings/apply`, which asks the running hub to restart and load the new
//! settings, and `GET /settings/restarting`, the wait page the apply redirects
//! to. The settings index keeps the quiet "Restart Letopis…" link to this page; the history page has none — the pending bar comes from the layout
//! while changes wait. The POST needs a fresh step-up:
//! a stale one answers [`stepup_redirect`]`("/settings/apply")` and no port
//! call; the confirm field must be `yes`, else 303 to the confirm page with
//! "Nothing was changed: the question was not answered." and no port call. Then
//! [`AdminPort::apply_settings`](letopis_core::ports::AdminPort::apply_settings):
//! `Done` 303s to `/settings/restarting`, `Refused` and a port failure flash on
//! `/settings`. Handlers log the action and the outcome kind only.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use letopis_core::admin::AdminReply;
use maud::html;
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::layout::{self, Ctx, Nav};
use crate::login::form_or_400;
use crate::message;
use crate::pages::confirm;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// The warning above the restart button: what
/// restarting costs, shown as plain text on the confirm page.
pub const APPLY_WARNING: &str = concat!(
    "Letopis restarts. If it is busy it first finishes, for up to 10 minutes. ",
    "This site and the chat are away meanwhile. Nothing is lost."
);

/// The wait page's states: one `role="status"` line the script
/// replaces — the hub first finishes its running work, then restarts, then the
/// wait is over. The time waited stands outside the line, so it is not read out
/// every 10 s.
const WAIT_STATE: &str = "Finishing running work…";

/// The give-up block after 660 s: the error message —
/// the text with the log command as `code` — and the "Look again" and
/// "Settings" actions.
const GIVE_UP_TEXT: &str =
    "The restart is taking longer than expected. Look at the log on the server: ";
const LOG_COMMAND: &str = "docker logs letopis-rs-hub";

/// The apply routes: the confirm page, the POST and the wait page. They live in
/// `protected` like every route that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/settings/apply", get(confirm_page).post(apply))
        .route("/settings/restarting", get(restarting_page))
}

/// `GET /settings/apply`: "Restart Letopis?", the whole [`APPLY_WARNING`], the
/// form that posts `/settings/apply` with the hidden `confirm=yes`, and Cancel
/// back to `/settings`. A stale step-up goes to `/stepup` first and comes back
/// here; nothing here calls the port.
pub async fn confirm_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: settings apply confirm");
        return stepup_redirect("/settings/apply");
    }
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/settings/apply");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    confirm::page(
        &ctx,
        "Settings",
        Nav::Settings,
        html! { "Restart Letopis?" },
        html! { (APPLY_WARNING) },
        html! {
            form method="post" action="/settings/apply" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-primary" { "Restart Letopis" }
            }
        },
        "/settings",
    )
}

/// The apply form body: the CSRF token and the confirm field of the confirm
/// page's hidden field.
#[derive(Deserialize)]
pub struct ApplyForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The confirm field: `"yes"`; anything else is the "Nothing was changed:
    /// the question was not answered." flash on the confirm page. A `POST`
    /// without it still does nothing.
    pub confirm: Option<String>,
}

/// The wait page's query: the mark the apply was made
/// from, as `from`. The page takes it as `data-start` only when it is exactly
/// 32 lowercase hex digits ([`is_mark`]); anything else — a hostile value, a
/// short or upper-case one — stands nowhere in the page and the running mark
/// takes its place.
#[derive(Deserialize)]
pub struct WaitQuery {
    /// The `from` value, when the address carries one.
    pub from: Option<String>,
}

/// Whether `text` is a start mark: exactly 32 lowercase hex digits.
fn is_mark(text: &str) -> bool {
    text.len() == 32
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `POST /settings/apply`: CSRF first, then the fresh step-up (a stale one is the
/// `303` to the step-up page for this action's own confirm page, no port call),
/// then the confirm field, then the port. `Done` 303s to
/// `/settings/restarting`; `Refused` and a port failure flash on `/settings`.
pub async fn apply(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<ApplyForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: settings apply");
        return stepup_redirect("/settings/apply");
    }
    if form.confirm.as_deref() != Some("yes") {
        tracing::debug!(outcome = "refused", "web: settings apply");
        return flash::redirect(
            "/settings/apply",
            FlashKind::Error,
            "Nothing was changed: the question was not answered.",
        );
    }
    match state.admin.apply_settings().await {
        Ok(AdminReply::Done(_text)) => {
            tracing::debug!(outcome = "done", "web: settings apply");
            // the wait page waits for a mark different
            // from the one this process answers with, so a reload or a "Look
            // again" after the hub is back does not wait for ever. When this
            // process has no mark: no `from`, and the script falls back to the
            // down-and-up rule.
            let location = match state.start_mark() {
                Some(mark) => format!("/settings/restarting?from={mark}"),
                None => "/settings/restarting".to_string(),
            };
            (StatusCode::SEE_OTHER, [(LOCATION, location.as_str())]).into_response()
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(outcome = "refused", "web: settings apply");
            settings_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(error = %error, "web: settings apply failed");
            settings_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// The `303` to the settings index with a flash.
fn settings_flash(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/settings", kind, text)
}

/// `GET /settings/restarting`: the wait page —
/// the indeterminate bar, the one `role="status"` line with its state and the
/// mark in `data-start` (the `from` when it is a mark, else the running mark),
/// the waited time outside the line, the hidden give-up block and the
/// `<noscript>` sentence with its Settings link. The script
/// (`/static/restart.js`) drives the states; the page works without it. No
/// inline script: the CSP is `default-src 'self'`.
pub async fn restarting_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Query(query): Query<WaitQuery>,
) -> Response {
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/settings/restarting");
    let from = query.from.as_deref().filter(|from| is_mark(from));
    let mark = from.unwrap_or_else(|| state.start_mark().unwrap_or(""));
    let look_again = from.map_or_else(
        || "/settings/restarting".to_string(),
        |from| format!("/settings/restarting?from={from}"),
    );
    let giveup = message::Message::new(
        message::Kind::Error,
        html! {
            (GIVE_UP_TEXT)
            code { (LOG_COMMAND) }
        },
    )
    .with_action(html! {
        a class="btn btn-quiet" href=(look_again) { "Look again" }
        " "
        a class="btn btn-quiet" href="/settings" { "Settings" }
    });
    let body = html! {
        h1 { "Restarting" }
        div id="restart-bar" class="restart-bar" aria-hidden="true" hidden {}
        p id="restart-wait" role="status" data-start=(mark) { (WAIT_STATE) }
        small class="hint" id="restart-waited" hidden {}
        div id="restart-giveup" hidden { (giveup.render()) }
        noscript {
            "Without JavaScript this page does not update by itself. "
            a href="/settings" { "Go to Settings" }
        }
        script src="/static/restart.js" {}
    };
    layout::page(&ctx, "Restarting", Some(Nav::Settings), body).into_response()
}

#[cfg(test)]
mod tests {
    use super::is_mark;

    /// A start mark is exactly 32 lowercase hex digits:
    /// the length and the characters both decide, so a short one, a long one
    /// and an upper-case one are not marks.
    #[test]
    fn is_mark_takes_only_the_lowercase_hex_32() {
        assert!(is_mark("0123456789abcdef0123456789abcdef"));
        assert!(!is_mark("0123456789abcdef0123456789abcde"));
        assert!(!is_mark("0123456789abcdef0123456789abcdef0"));
        assert!(!is_mark("0123456789ABCDEF0123456789ABCDEF"));
    }
}
