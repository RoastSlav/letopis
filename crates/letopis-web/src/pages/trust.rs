//! The trust routes: `GET /trust` is the
//! old trust address — a `303` to `/ai`, the one page that shows the providers
//! and carries the trust buttons; `GET /trust/trust?provider=` — the confirm
//! page that asks before a trust that gives a provider sensitive data — and the
//! POSTs that carry them out, `POST /trust/trust` and `POST /trust/untrust`.
//! Every way back, every step-up target and every flash of the two actions leads
//! to `/ai`: a flash does not survive the redirect from `/trust`. A provider the
//! port does not list is not shown, and every name is escaped by maud.

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use letopis_core::admin::AdminReply;
use maud::html;
use serde::Deserialize;

use crate::csrf;
use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::layout::{Ctx, Nav};
use crate::login::form_or_400;
use crate::pages::confirm;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// The longest provider name kept: 64 characters; an empty or longer one is a
/// 400 on the POST and a 404 on the confirm page.
const MAX_PROVIDER_LEN: usize = 64;

/// The trust routes: the old address's redirect, the provider's confirm page
/// (the `GET` of the trust action) and the two POSTs that carry the card
/// actions. They live in `protected` like every route that touches the user's
/// data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/trust", get(trust_redirect))
        .route("/trust/trust", get(trust_confirm).post(trust))
        .route("/trust/untrust", post(untrust))
}

/// `GET /trust`: the old trust address — a `303` to `/ai`, where the
/// providers and their trust stand as one page now. No flash rides it: every
/// message of the two actions leads to `/ai` directly.
pub async fn trust_redirect() -> Response {
    (StatusCode::SEE_OTHER, [(LOCATION, "/ai")]).into_response()
}

/// The provider's confirm page's address: the trust action with the name
/// percent-encoded ([`fmt::pct`]), so an odd name still lands on its own page.
/// The AI page's Trust buttons link through this; both modules share it.
pub(crate) fn confirm_path(provider: &str) -> String {
    format!("/trust/trust?provider={}", fmt::pct(provider))
}

/// The confirm page's query: the provider's name from the page's link.
#[derive(Deserialize)]
pub struct ProviderQuery {
    /// The provider's name. The page looks it up and prints the looked-up name,
    /// never this one; a name that cannot be confirmed is the 404.
    provider: Option<String>,
}

/// `GET /trust/trust?provider=`: "Trust <name>?", the sentence that says what the
/// provider may then receive, the form that posts `/trust/trust` with the hidden
/// `confirm=yes` and the name from the record, and Cancel back to `/ai`. A stale step-up goes to `/stepup` first and comes back here; a
/// provider that is already trusted is the `303` to `/ai`. Nothing here calls
/// the port's changing side.
pub async fn trust_confirm(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Query(params): Query<ProviderQuery>,
) -> Response {
    let Some(provider) = provider_of(&params.provider) else {
        return confirm::not_found();
    };
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: trust confirm");
        return stepup_redirect(&confirm::next(&confirm_path(&provider), "/ai"));
    }
    let providers = match state.admin.providers().await {
        Ok(providers) => providers,
        Err(error) => return internal_error("trust", &error),
    };
    let Some(found) = providers.iter().find(|entry| entry.name == provider) else {
        return confirm::not_found();
    };
    if found.trusted {
        return trust_flash(FlashKind::Note, "Already trusted.");
    }
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), &confirm_path(&found.name));
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    confirm::page(
        &ctx,
        "Trust",
        Nav::Ai,
        html! { "Trust " (found.name) "?" },
        html! {
            (found.name) " may then receive sensitive personal data (health, money, identity …)"
        },
        html! {
            form method="post" action="/trust/trust" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="provider" value=(found.name);
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-primary" { "Trust" }
            }
        },
        "/ai",
    )
}

/// The trust and untrust form bodies: the CSRF token, the hidden `provider` and
/// (trust only) the confirm field.
#[derive(Deserialize)]
pub struct TrustForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The provider's name; empty or over [`MAX_PROVIDER_LEN`] characters is a
    /// 400.
    pub provider: Option<String>,
    /// The confirm field of the confirm page's hidden field (trust only):
    /// `"yes"`; anything else is the "Nothing was changed: the question was not
    /// answered." flash and no port call. A `POST` without it still does nothing.
    pub confirm: Option<String>,
}

/// `POST /trust/trust`: CSRF first, then the provider's shape (a bad one is 400
/// before the step-up, so the step-up's `next` can carry the name), then the
/// fresh step-up — a stale one is the `303` to the step-up page for this
/// action's own confirm page — then the confirm field, then
/// [`AdminPort::trust_provider`](letopis_core::ports::AdminPort::trust_provider)
/// with `confirmed = true`. The port's text is the flash — `Done` ok, `Refused`
/// error ("no provider named x") — or the generic sentence for a port failure;
/// `303` back to `/ai` either way. The log carries the action, the
/// provider name and the outcome kind only.
pub async fn trust(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<TrustForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let Some(provider) = provider_of(&form.provider) else {
        tracing::debug!(outcome = "bad-provider", "web: trust");
        return bad_request();
    };
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: trust");
        return stepup_redirect(&confirm::next(&confirm_path(&provider), "/ai"));
    }
    if form.confirm.as_deref() != Some("yes") {
        tracing::debug!(outcome = "refused", "web: trust");
        return flash::redirect(
            &confirm_path(&provider),
            FlashKind::Error,
            "Nothing was changed: the question was not answered.",
        );
    }
    match state.admin.trust_provider(&provider, true).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(provider = %provider, outcome = "done", "web: trust");
            trust_flash(FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(provider = %provider, outcome = "refused", "web: trust");
            trust_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(provider = %provider, error = %error, "web: trust failed");
            trust_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// `POST /trust/untrust`: CSRF first, then the fresh step-up (both directions
/// need it), then the provider's shape, then
/// [`AdminPort::untrust_provider`](letopis_core::ports::AdminPort::untrust_provider).
/// Same flashes as [`trust`], to `/ai`; the log carries the action, the
/// provider name and the outcome kind only.
pub async fn untrust(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<TrustForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: untrust");
        return stepup_redirect("/ai");
    }
    let Some(provider) = provider_of(&form.provider) else {
        tracing::debug!(outcome = "bad-provider", "web: untrust");
        return bad_request();
    };
    match state.admin.untrust_provider(&provider).await {
        Ok(AdminReply::Done(text)) => {
            tracing::debug!(provider = %provider, outcome = "done", "web: untrust");
            trust_flash(FlashKind::Ok, &text)
        }
        Ok(AdminReply::Refused(text)) => {
            tracing::debug!(provider = %provider, outcome = "refused", "web: untrust");
            trust_flash(FlashKind::Error, &text)
        }
        Err(error) => {
            tracing::warn!(provider = %provider, error = %error, "web: untrust failed");
            trust_flash(FlashKind::Error, "Could not reach the settings store.")
        }
    }
}

/// The provider name when its shape is valid: present, non-empty and at most
/// [`MAX_PROVIDER_LEN`] characters; `None` otherwise (the plain 400). The value
/// itself is never logged.
fn provider_of(provider: &Option<String>) -> Option<String> {
    let provider = provider.as_deref()?;
    if provider.is_empty() || provider.chars().count() > MAX_PROVIDER_LEN {
        return None;
    }
    Some(provider.to_string())
}

/// The `303` to the AI page with a flash: every message of the two
/// actions lands on `/ai`, where the cards show what holds until the restart.
fn trust_flash(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/ai", kind, text)
}

/// The plain 400: a provider that is empty or over [`MAX_PROVIDER_LEN`]
/// characters, the form's own wording like the settings handlers'.
fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request").into_response()
}
