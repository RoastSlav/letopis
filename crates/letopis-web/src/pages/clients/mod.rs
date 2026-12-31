//! The API clients pages: `GET /clients` — every
//! named caller of the HTTP API, newest first, one row per live client (the
//! name, the trust tag, what it may do, the last call) and no button in any
//! row, the revoked ones in a closed `<details>`; `GET /clients/c/{name}` —
//! the one client's page with its actions; `GET /clients/new` — the add form
//! on its own page; the two confirm pages of (`GET /clients/trust`,
//! `GET /clients/revoke`), whose Cancel and return go to the client's page;
//! and the five POSTs of the add form and the actions. Every value is escaped
//! by maud; the scope words come from [`crate::labels`]'s exhaustive match,
//! never from text comparisons.

pub mod actions;
pub mod add;
pub mod confirm;
pub mod forms;
pub mod list;
pub mod new;
pub mod page;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use letopis_core::api_client::MAX_NAME_CHARS;

use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::state::WebState;

/// The clients pages' routes: the list, the client's page under its own `/clients/c/` prefix — `new`, `add`, `revoke`,
/// `trust`, `untrust` and `scopes` are all valid client names, so no client
/// page ever collides with an action's address — the two confirm pages of
/// and the five POSTs of the add form and the row actions. They
/// live in `protected` like every route that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/clients", get(list::page))
        .route("/clients/c/{name}", get(page::page))
        .route("/clients/new", get(new::page))
        .route("/clients/add", post(add::add_client))
        .route(
            "/clients/revoke",
            get(confirm::revoke_page).post(actions::revoke),
        )
        .route("/clients/scopes", post(actions::scopes))
        .route(
            "/clients/trust",
            get(confirm::trust_page).post(actions::trust),
        )
        .route("/clients/untrust", post(actions::untrust))
}

/// The `303` back to `/clients` with a flash (POSTs): the revoke
/// and the "no live client" refusals land here.
pub(crate) fn back(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/clients", kind, text)
}

/// The one client's page address: `/clients/c/{name}` with the name
/// percent-encoded ([`fmt::pct`]), so an odd name lands on its own page.
pub(crate) fn client_path(name: &str) -> String {
    format!("/clients/c/{}", fmt::pct(name))
}

/// The client's link to one of its confirm pages: the address with the name
/// percent-encoded ([`fmt::pct`]), so an odd name still lands on its own page.
pub(crate) fn confirm_link(action: &str, name: &str) -> String {
    format!("{action}?name={}", fmt::pct(name))
}

/// The `303` back to the client's page with a flash (the row actions,
/// the trust and the scopes POSTs come back to the page they acted from).
pub(crate) fn back_to_client(name: &str, kind: FlashKind, text: &str) -> Response {
    flash::redirect(&client_path(name), kind, text)
}

/// The `303` back to the add page with a flash (every add refusal
/// lands there; what was typed does not survive it, the fresh code being the
/// gate on the way).
pub(crate) fn back_to_new(kind: FlashKind, text: &str) -> Response {
    flash::redirect("/clients/new", kind, text)
}

/// The plain 400: a value of bad shape, the form's own wording like the
/// settings handlers'.
pub(crate) fn bad_request() -> Response {
    (StatusCode::BAD_REQUEST, "Bad request").into_response()
}

/// The client name when its shape is valid: present, non-empty and at most
/// [`MAX_NAME_CHARS`] characters; `None` otherwise. The row-action POSTs answer
/// it with the plain 400, the confirm pages with the plain 404. The value itself
/// is never logged.
pub(crate) fn shaped_name(name: Option<&str>) -> Option<String> {
    let name = name?;
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return None;
    }
    Some(name.to_string())
}

/// The value of the first field named `name`, if present. The POST handlers
/// read the form as `Vec<(String, String)>` pairs (repeated checkbox fields
/// included) and pick their fields out of it.
pub(crate) fn field<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Every value of the repeated field `name`, in order.
pub(crate) fn fields<'a>(
    pairs: &'a [(String, String)],
    name: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    pairs
        .iter()
        .filter(move |(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}
