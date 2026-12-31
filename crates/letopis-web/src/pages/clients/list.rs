//! The clients list: one row per live client — the
//! name linking to its page ([`client_path`]), the "Sees sensitive items" tag
//! when trusted (an empty cell otherwise, which the sheet hides), what it may
//! do as the scope words ([`crate::labels`]'s exhaustive match) and the last
//! call ("not used yet" when there is none) — and no button in any row: the
//! actions live on the client's page. The heading row is a grid with areas: the heading, the real "Add client" button and the
//! intro — on a phone the areas stack heading, intro, button, from 40rem up
//! the button stands at the row's right end of the heading's line. The
//! revoked clients sit in a closed `<details>` "N revoked" with their
//! revocation dates.

use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::admin::ClientView;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list, list_stacked};
use crate::pages::clients::client_path;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// `GET /clients`: the live clients, newest first, one row each, the revoked
/// ones in their closed drawer. A failing admin port is the plain 500
/// ([`internal_error`]); the cause goes to the server log, never the page.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let clients = match state.admin.clients().await {
        Ok(clients) => clients,
        Err(error) => return internal_error("clients", &error),
    };
    let now = state.deps.clock.now();
    let ctx = Ctx::from_current(&current, now, "/clients");
    let tz = state.deps.clock.time_zone();
    let live: Vec<&ClientView> = clients
        .iter()
        .filter(|client| client.revoked_at.is_none())
        .collect();
    let revoked: Vec<&ClientView> = clients
        .iter()
        .filter(|client| client.revoked_at.is_some())
        .collect();
    let body = html! {
        div class="page-head clients-head" {
            h1 { "API clients" }
            a class="btn btn-secondary" href="/clients/new" { "Add client" }
            p class="intro" {
                "Apps and computers that may use Letopis. A trusted one also sees sensitive items."
            }
        }
        @if clients.is_empty() {
            p { "No API clients yet." }
        } @else {
            @if live.is_empty() {
                p { "No live clients." }
            } @else {
                (live_list(&live, now, &tz))
            }
            (revoked_details(&revoked, now, &tz))
        }
    };
    layout::page(&ctx, "API clients", Some(Nav::Clients), body).into_response()
}

/// The live clients' list (always stacked): the name
/// links to the client's page, the trust is the tag and nothing else, the
/// scopes read as their words under the "May" head, and the last call is a
/// date or "not used yet". No button stands in a row:
/// every action lives on the client's page.
fn live_list(live: &[&ClientView], now: Timestamp, tz: &TimeZone) -> Markup {
    let cols = [
        Col::new("Name", Role::Title),
        Col::new("Trust", Role::Status),
        Col::new("May", Role::Text),
        Col::new("Last call", Role::Date),
    ];
    let rows: Vec<Vec<Markup>> = live
        .iter()
        .map(|client| {
            vec![
                html! { a href=(client_path(&client.name)) { (client.name) } },
                if client.trusted {
                    html! { "Sees sensitive items" }
                } else {
                    Markup::default()
                },
                html! { (labels::scope_words(&client.scopes)) },
                if let Some(last) = client.last_call {
                    fmt::date_cell(last, now, tz)
                } else {
                    html! { "not used yet" }
                },
            ]
        })
        .collect();
    list_stacked("Clients", &cols, rows)
}

/// The revoked clients in their closed drawer: `<details>` with the
/// count as its summary and one row each — the name, no link (a revoked name
/// is the 404 on its page) and the revocation date. Nothing at none.
fn revoked_details(revoked: &[&ClientView], now: Timestamp, tz: &TimeZone) -> Markup {
    if revoked.is_empty() {
        return Markup::default();
    }
    let cols = [
        Col::new("Name", Role::Title),
        Col::new("Revoked", Role::Date),
    ];
    let rows: Vec<Vec<Markup>> = revoked
        .iter()
        .map(|client| {
            vec![
                html! { (client.name) },
                match client.revoked_at {
                    Some(at) => fmt::date_cell(at, now, tz),
                    None => Markup::default(),
                },
            ]
        })
        .collect();
    html! {
        details class="revoked" {
            summary { (revoked.len()) " revoked" }
            (list("Revoked clients", &cols, rows))
        }
    }
}
