//! The two confirm pages of the API clients: `GET
//! /clients/trust?name=` — the question before a trust that gives a client
//! access to sensitive data — and `GET /clients/revoke?name=` — the question
//! before a revoke that cannot be undone. Both read the name from the query only
//! to look the client up; every name a page prints comes from the looked-up
//! record. A name of bad shape, one no client holds and one that is revoked is
//! the plain 404; a client that is already trusted is the `303` to the client's
//! page with the note. Cancel and the POSTs' return go to the client's page
//! (the revoke's done to the list). Nothing here changes anything: the forms
//! post to their own routes, which keep every check they have.

use axum::extract::Extension;
use axum::extract::Query;
use axum::extract::State;
use axum::response::Response;
use letopis_core::admin::ClientView;
use maud::html;
use serde::Deserialize;

use crate::flash::FlashKind;
use crate::fmt;
use crate::layout::{Ctx, Nav};
use crate::pages::clients::{back_to_client, client_path, shaped_name};
use crate::pages::confirm;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// The query the two pages read: the client's name, from the list page's link.
#[derive(Deserialize)]
pub struct NameQuery {
    /// The client's name. The page looks it up and prints the looked-up name,
    /// never this one; a name that cannot be confirmed is the 404.
    name: Option<String>,
}

/// `GET /clients/trust?name=`: "Trust <name>?", the sentence that says what the
/// client may then be shown, the form that posts `/clients/trust` with the
/// hidden `confirm=yes` and the name from the record, and Cancel back to the
/// client's page. A stale step-up goes to `/stepup` first and comes
/// back here.
pub async fn trust_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Query(params): Query<NameQuery>,
) -> Response {
    let Some(name) = shaped_name(params.name.as_deref()) else {
        return confirm::not_found();
    };
    if !stepped_up(&current, state.deps.clock.now()) {
        tracing::debug!(outcome = "step-up", "web: client trust confirm");
        return stepup_redirect(&confirm::next(
            &page_path("/clients/trust", &name),
            "/clients",
        ));
    }
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("clients trust confirm", &error),
    };
    let Some(client) = live(&clients, &name) else {
        return confirm::not_found();
    };
    if client.trusted {
        return back_to_client(&client.name, FlashKind::Note, "Already trusted.");
    }
    let ctx = Ctx::from_current(
        &current,
        state.deps.clock.now(),
        &page_path("/clients/trust", &name),
    );
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    confirm::page(
        &ctx,
        "API clients",
        Nav::Clients,
        html! { "Trust " (client.name) "?" },
        html! { "Once trusted, this client may then be shown sensitive personal data." },
        html! {
            form method="post" action="/clients/trust" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(client.name);
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-primary" { "Trust" }
            }
        },
        &client_path(&client.name),
    )
}

/// `GET /clients/revoke?name=`: "Revoke <name>?", the two sentences that say
/// what revoke costs — "Its token stops working at once. This cannot be
/// undone." (the question keeps both; the client's page
/// stands the first alone before its button) — the form that posts
/// `/clients/revoke` with the name from the record, and Cancel back to the
/// client's page (the POST's done lands on the list). Revoke gives no
/// access, so it needs no fresh code.
pub async fn revoke_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Query(params): Query<NameQuery>,
) -> Response {
    let Some(name) = shaped_name(params.name.as_deref()) else {
        return confirm::not_found();
    };
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("clients revoke confirm", &error),
    };
    let Some(client) = live(&clients, &name) else {
        return confirm::not_found();
    };
    let ctx = Ctx::from_current(
        &current,
        state.deps.clock.now(),
        &page_path("/clients/revoke", &name),
    );
    let csrf = ctx
        .session
        .as_ref()
        .map(|session| session.csrf.clone())
        .unwrap_or_default();
    confirm::page(
        &ctx,
        "API clients",
        Nav::Clients,
        html! { "Revoke " (client.name) "?" },
        html! { "Its token stops working at once. This cannot be undone." },
        html! {
            form method="post" action="/clients/revoke" {
                input type="hidden" name="csrf" value=(csrf);
                input type="hidden" name="name" value=(client.name);
                input type="hidden" name="confirm" value="yes";
                button type="submit" class="btn btn-danger" { "Revoke" }
            }
        },
        &client_path(&client.name),
    )
}

/// The live client of `name`: `None` when no client holds it or it is revoked —
/// the plain 404 in both cases.
fn live<'a>(clients: &'a [ClientView], name: &str) -> Option<&'a ClientView> {
    clients
        .iter()
        .find(|client| client.name == name && client.revoked_at.is_none())
}

/// The confirm page's own address, for the nav's `next`: the name is
/// percent-encoded ([`fmt::pct`]), so an odd name comes back to the same page.
fn page_path(action: &str, name: &str) -> String {
    format!("{action}?name={}", fmt::pct(name))
}
