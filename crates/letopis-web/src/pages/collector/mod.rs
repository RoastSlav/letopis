//! The collector settings page: `GET /collector` — one card per client
//! the desktop collector may run as, over the `[collector.<client>]` settings
//! section stores — and `POST /collector/save` ([`save`]), which writes one
//! client's whole object through the settings path (one history entry, one Undo).
//! The cards are [`view`], the pure form code is [`form`]. Which clients are listed
//! comes from data: the live API clients with the `collect` scope, plus every name
//! a stored section already carries — never a fixed table.

pub mod form;
pub mod save;
pub mod view;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use letopis_core::admin::{ClientView, KeyView, SectionView};
use letopis_core::api_client::Scope;
use maud::html;

use crate::layout::{self, Ctx, Nav};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// The body limit of the save POST: three MiB, so the four lists of 200 entries of
/// 500 characters the page allows are not cut by the global 16 KiB. A long list is saved, never lost to a 413.
const SAVE_BODY_LIMIT: usize = 3 * 1024 * 1024;

/// The collector page's routes: the page and its one POST. They live in
/// `protected` like every route that touches the user's data, and the POST
/// carries the route-level body limit its lists need.
pub fn routes() -> Router<WebState> {
    Router::new().route("/collector", get(page)).route(
        "/collector/save",
        post(save::save).layer(DefaultBodyLimit::max(SAVE_BODY_LIMIT)),
    )
}

/// `GET /collector`: the cards, one per client. A port failure is the plain 500
/// ([`internal_error`]); the cause goes to the server log, never the page.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let sections = match state.admin.sections().await {
        Ok(sections) => sections,
        Err(error) => return internal_error("collector", &error),
    };
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("collector", &error),
    };
    let stored = form::client_views(&collector_keys(&sections));
    let live = live_clients(&clients);
    let (cards, stray) = view::cards(&stored, &live, None);
    let ctx = Ctx::from_current(&current, state.deps.clock.now(), "/collector");
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let body = html! {
        h1 { "Collector settings" }
        (view::body(&cards, &csrf, stray.as_deref()))
    };
    layout::page(&ctx, "Collector settings", Some(Nav::Collector), body).into_response()
}

/// The stored `collector` keys: the section's keys, and none when the hub lists no
/// `collector` section.
pub(crate) fn collector_keys(sections: &[SectionView]) -> Vec<KeyView> {
    sections
        .iter()
        .find(|section| section.name == "collector")
        .map_or_else(Vec::new, |section| section.keys.clone())
}

/// The live collector clients: not revoked, holding the `collect` scope.
pub(crate) fn live_clients(clients: &[ClientView]) -> Vec<String> {
    clients
        .iter()
        .filter(|client| client.revoked_at.is_none() && client.scopes.contains(&Scope::Collect))
        .map(|client| client.name.clone())
        .collect()
}
