//! The secrets page: `GET /secrets` — every stored secret's
//! name and its Changed date, and the one sentence about where a value is set.
//! The "Stored" column stands only when at least one row differs, and empty
//! where it equals Changed. No value, no form and no input on the page: the
//! port's [`SecretName`] has no field for a value, so none can reach it, and
//! nothing on the page hints at a value's length or content.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::{Timestamp, tz::TimeZone};
use letopis_core::admin::SecretName;
use maud::{Markup, html};

use crate::fmt;
use crate::layout::{self, Ctx, Nav};
use crate::list::{Col, Role, list};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// The secrets page's one route: the list. Read-only, behind the session
/// middleware like every page.
pub fn routes() -> Router<WebState> {
    Router::new().route("/secrets", get(page))
}

/// `GET /secrets`: the hint above the table — "No secrets stored." when the port
/// lists none. A failing admin port is the plain 500
/// ([`internal_error`]); the cause goes to the server log, never the page.
pub async fn page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let secrets = match state.admin.secret_names().await {
        Ok(secrets) => secrets,
        Err(error) => return internal_error("secrets", &error),
    };
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, "/secrets");
    let body = html! {
        h1 { "Secrets" }
        p class="intro" {
            "Values are never shown here. Set one on the server: "
            code { "letopis secret set <name>" }
            ", then point a setting at it as "
            code { "secret:<name>" }
            " (Settings)."
        }
        @if secrets.is_empty() {
            p { "No secrets stored." }
        } @else {
            (table(&secrets, now, &tz))
        }
    };
    layout::page(&ctx, "Secrets", Some(Nav::Secrets), body).into_response()
}

/// The table (through the one list component): one row per secret —
/// name and the Changed date, the dates in the user's zone; "today 11:59" says
/// the age, so no age stands in brackets. The "Stored" column stands only when
/// at least one row differs — created in another minute than the secret
/// changed — and empty where it reads the same minute as Changed: two dates of one minute read alike, so the cell would only repeat it.
/// The cells do not repeat their headers. Every name is
/// escaped by maud.
fn table(secrets: &[SecretName], now: Timestamp, tz: &TimeZone) -> Markup {
    let stored_stands = secrets
        .iter()
        .any(|secret| !same_minute(secret.created_at, secret.updated_at));
    let mut cols = vec![
        Col::new("Name", Role::Title),
        Col::new("Changed", Role::Date),
    ];
    if stored_stands {
        cols.push(Col::new("Stored", Role::Date));
    }
    let rows: Vec<Vec<Markup>> = secrets
        .iter()
        .map(|secret| {
            let mut row = vec![
                html! { (secret.name) },
                fmt::date_cell(secret.updated_at, now, tz),
            ];
            if stored_stands {
                row.push(if same_minute(secret.created_at, secret.updated_at) {
                    Markup::default()
                } else {
                    fmt::date_cell(secret.created_at, now, tz)
                });
            }
            row
        })
        .collect();
    list("Secrets", &cols, rows)
}

/// Whether two times read the same minute: the minute
/// boundaries align, since every zone's offset is a whole number of minutes,
/// so the page's dates read alike for the two or not.
fn same_minute(a: Timestamp, b: Timestamp) -> bool {
    a.as_second().div_euclid(60) == b.as_second().div_euclid(60)
}
