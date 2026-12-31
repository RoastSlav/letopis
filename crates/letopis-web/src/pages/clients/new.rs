//! `GET /clients/new`: the add form on its own page — the
//! name, the scopes with the defaults pre-checked, "May see sensitive items"
//! with the sentence that explains it. Every add needs a fresh code: a stale
//! one sends to the step-up first and comes back here, and the form's POST
//! keeps its own fresh-code check as today.

use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use maud::html;

use crate::layout::{self, Ctx, Nav};
use crate::pages::clients::forms;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// `GET /clients/new`: the add form. A failing plugin read is the plain 500
/// ([`internal_error`]); the cause goes to the server log, never the page.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: add client page");
        return stepup_redirect("/clients/new");
    }
    let plugins = match state.admin.plugin_names().await {
        Ok(plugins) => plugins,
        Err(error) => return internal_error("add client", &error),
    };
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/clients/new");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = html! {
        h1 { "Add a client" }
        (forms::add_form(&csrf, &plugins))
    };
    layout::page(&ctx, "API clients", Some(Nav::Clients), body).into_response()
}
