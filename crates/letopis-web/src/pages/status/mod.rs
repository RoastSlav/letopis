//! The start page: `GET /` — what needs the user, what is due today,
//! and how it runs. Three parts: **Needs you** ([`needs`]) — one row per cause,
//! each a sentence with the number first and its link at the row's right end;
//! **Today** ([`today`]) — tasks and events due today, then the overdue ones,
//! at most [`today::TODAY_SHOWN`] with the rest in a `<details>` "Show all" —
//! then **Last changes**, the five newest runs; and **System** ([`system`]), a
//! `<details>` closed when nothing in it is wrong, holding the models, the
//! saved counts, the spend and the jobs table. The reads run together
//! (`join!`); one that fails shows "Could not read this." where it is used,
//! never a 500 for the whole page.
//!
//! A failed job's error text can quote model output or a capture, so it follows
//! the session's "show sensitive" switch: off, a failed row carries
//! its kind and time only; on, the error appears cut and escaped. A sensitive
//! item leaves Today with no trace while the switch is off.

use axum::Router;
use axum::extract::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use maud::html;

use crate::layout::{self, Ctx, Nav};
use crate::session_mw::Current;
use crate::state::WebState;

mod needs;
mod system;
mod today;

/// The agenda window: one day, so the read carries today's entries and the
/// overdue list only.
const TODAY_WINDOW_DAYS: u32 = 1;

/// The status page's routes: `/` is the page, `/status` is the bookmark redirect
/// to it. Both live in `protected`.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/", get(status_page))
        .route("/status", get(to_root))
}

/// `GET /status`: the stable URL for bookmarks — `303` to `/`, the page's home.
pub async fn to_root() -> Response {
    (StatusCode::SEE_OTHER, [(LOCATION, "/")]).into_response()
}

/// `GET /`: the start page. The five reads run together — the status
/// view, today's agenda, the inbox count, the plugins and the monthly budget —
/// and each failure stands as "Could not read this." where its data would be,
/// never a 500 for the whole page. The switch rides the agenda read as its
/// `trusted` flag, so sensitive entries are filtered before the read's caps cut;
/// the page filters them again as a second guard.
pub async fn status_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let ctx = Ctx::from_current(&current, now, "/");
    let show_sensitive = ctx
        .session
        .as_ref()
        .is_some_and(|session| session.show_sensitive);
    // The inbox number: the one the session middleware has already read;
    // read it only when the middleware left `None`.
    let waiting = current.waiting;
    let (status, agenda, inbox, plugins, budget) = tokio::join!(
        state.admin.status(),
        letopis_engine::api_reads::upcoming(&state.deps, Some(TODAY_WINDOW_DAYS), show_sensitive),
        async {
            match waiting {
                Some(count) => Ok(count),
                None => letopis_engine::proposals::inbox_count(&state.deps).await,
            }
        },
        state.admin.plugins(),
        state.admin.monthly_budget_usd(),
    );
    // One line per failed read, right after the join: the
    // error's kind only — never an item's text.
    if let Err(error) = &status {
        tracing::warn!(error = %error, "home: the status read failed");
    }
    if let Err(error) = &agenda {
        tracing::warn!(error = %error, "home: the today read failed");
    }
    if let Err(error) = &inbox {
        tracing::warn!(error = %error, "home: the inbox count read failed");
    }
    if let Err(error) = &plugins {
        tracing::warn!(error = %error, "home: the plugins read failed");
    }
    if let Err(error) = &budget {
        tracing::warn!(error = %error, "home: the budget read failed");
    }
    let body = html! {
        h1 { "Home" }
        (needs::needs_you(&status, &inbox, &plugins, &budget))
        (today::today(&agenda, show_sensitive))
        (today::last_changes(&status, now, &tz))
        (system::system(&status, &budget, show_sensitive, &tz))
    };
    layout::page(&ctx, "Home", Some(Nav::Status), body).into_response()
}
