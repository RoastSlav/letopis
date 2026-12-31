//! The client's page: `GET /clients/c/{name}` — the one client's
//! facts and every one of its actions on the page: "What it may do" with the
//! scope boxes and Save, "Sensitive items" with the sentence of `/ai` ("May
//! see sensitive items." / the [`crate::labels`] never-sensitive line) and the
//! Trust… / Stop trusting button, "Revoke…" (danger) at the end. The actions
//! post to their own routes and come back here; the revoke goes to the list.
//! Only live names stand here: an unknown or a revoked one is the plain 404,
//! and the name in the address never reaches the page.

use axum::extract::Extension;
use axum::extract::Path;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use letopis_core::admin::ClientView;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::pages::clients::confirm_link;
use crate::pages::clients::forms;
use crate::pages::clients::{client_path, shaped_name};
use crate::pages::confirm;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// `GET /clients/c/{name}`: the page. The name arrives percent-decoded by the
/// router; the shape check and the live lookup answer a bad or revoked name
/// with the plain 404 ([`confirm::not_found`]). A failing admin port is the
/// plain 500 ([`internal_error`]); the cause goes to the server log only.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(name): Path<String>,
) -> Response {
    let Some(name) = shaped_name(Some(name.as_str())) else {
        return confirm::not_found();
    };
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("client page", &error),
    };
    let Some(client) = clients
        .iter()
        .find(|client| client.name == name && client.revoked_at.is_none())
    else {
        return confirm::not_found();
    };
    let plugins = match state.admin.plugin_names().await {
        Ok(plugins) => plugins,
        Err(error) => return internal_error("client page", &error),
    };
    let now = state.deps.clock.now();
    let path = client_path(&client.name);
    let ctx = Ctx::from_current(&current, now, &path);
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    let tz = state.deps.clock.time_zone();
    let body = html! {
        h1 { (client.name) }
        p class="intro" {
            "Added " (fmt::date_cell(client.created_at, now, &tz))
            " · "
            @if let Some(last) = client.last_call {
                "Last call " (fmt::date_cell(last, now, &tz))
            } @else {
                "not used yet"
            }
        }
        section {
            h2 { "What it may do" }
            (forms::scopes_form(client, &csrf, &plugins))
        }
        section {
            h2 { "Sensitive items" }
            p {
                @if client.trusted {
                    "May see sensitive items."
                } @else {
                    (labels::provider_never_sensitive_line())
                }
            }
            (trust_action(client, &csrf))
        }
        section {
            h2 { "Revoke" }
            p { "Its token stops working at once." }
            a class="btn btn-danger" href=(confirm_link("/clients/revoke", &client.name)) {
                "Revoke…"
            }
        }
    };
    layout::page(&ctx, "API clients", Some(Nav::Clients), body).into_response()
}

/// The trust action of the "Sensitive items" section: the stop form
/// when trusted — it needs no step-up, it only narrows access — and the link
/// to the trust question page when not. Both come back to this page.
fn trust_action(client: &ClientView, csrf: &str) -> Markup {
    if client.trusted {
        html! {
            form method="post" action="/clients/untrust" class="client-form" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(client.name);
                button type="submit" class="btn btn-secondary" { "Stop trusting" }
            }
        }
    } else {
        html! {
            a class="btn btn-secondary" href=(confirm_link("/clients/trust", &client.name)) {
                "Trust…"
            }
        }
    }
}
