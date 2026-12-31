//! The pages: one module per page, its routes merged here into the
//! router's `protected` part ([`crate::router`]). Every page adds its
//! module and one line to [`routes`].

use std::fmt;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use maud::html;

use crate::layout::{self, Ctx, Nav};
use crate::session_mw::Current;
use crate::state::WebState;

pub mod ai;
pub mod captures;
pub mod chat;
pub mod clients;
pub mod collector;
pub mod confirm;
pub mod edit;
pub mod history;
pub mod inbox;
pub mod item;
pub mod item_parts;
pub mod items;
pub mod jobs_table;
pub mod json_view;
pub mod log;
pub mod log_run;
pub mod log_undo;
pub mod plugin_actions;
pub mod plugins;
pub mod secrets;
pub mod sens;
pub mod settings;
pub mod standing;
pub mod status;
pub mod tasks;
#[cfg(test)]
mod testutil;
pub mod trust;
pub mod usage;

/// Every page's routes, merged: `/` is the status page, `/status` redirects to
/// it, `/captures/unprocessed` the messages never processed, `/inbox`
/// the inbox, `/log` the change log list, `/log/{run}` one run and
/// its undo POSTs, `/items` the items list, `/items/{id}` one item in full,
/// `/items/{id}/edit` the item editor, `/trust` the old trust address, a `303`
/// to `/ai`, `/clients` the API clients list, `/collector` the
/// collector settings, `/secrets` the stored secrets' names and ages,
/// `/plugins` the plugins list, `/plugins/{name}/review` the plugin
/// review page, `/ai` the AI connections, `/tasks` the AI tasks pages, `/usage` the usage page and the chat page. Later
/// page units merge their `routes()` here.
pub fn routes() -> Router<WebState> {
    Router::new()
        .merge(status::routes())
        .merge(captures::routes())
        .merge(chat::routes())
        .merge(inbox::routes())
        .merge(log::routes())
        .merge(log_run::routes())
        .merge(log_undo::routes())
        .merge(items::routes())
        .merge(item::routes())
        .merge(edit::routes())
        .merge(standing::routes())
        .merge(history::routes())
        .merge(settings::routes())
        .merge(trust::routes())
        .merge(clients::routes())
        .merge(collector::routes())
        .merge(secrets::routes())
        .merge(plugins::routes())
        .merge(plugin_actions::routes())
        .merge(ai::routes())
        .merge(tasks::routes())
        .merge(usage::routes())
}

/// A store or port failure on a page: `500` with the plain sentence and the
/// cause to the server log only. `context` names the page; no request value
/// (path, form, token) is ever logged.
pub fn internal_error(context: &str, error: &dyn fmt::Display) -> Response {
    tracing::warn!("web: {context}: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong. See the server log.",
    )
        .into_response()
}

/// The hidden-page shell, shared by the item page and
/// the standing pages: the heading, the button that turns the switch on and
/// comes back to `next`, and the layout at `status`. Nothing else stands — no
/// id, no counts, no links: the page's own words stay out with the switch.
pub(crate) fn sensitive_notice(
    current: &Current,
    now: Timestamp,
    heading: &str,
    next: &str,
    title: &str,
    nav: Option<Nav>,
    status: StatusCode,
) -> Response {
    let ctx = Ctx::from_current(current, now, next);
    let body = html! {
        h1 { (heading) }
        form method="post" action="/session/sensitive" class="inbox-reveal" {
            input type="hidden" name="csrf" value=(current.view.csrf_token.as_str());
            input type="hidden" name="on" value="1";
            input type="hidden" name="next" value=(next);
            button type="submit" class="btn btn-secondary" { "Show sensitive things" }
        }
    };
    (status, layout::page(&ctx, title, nav, body)).into_response()
}
