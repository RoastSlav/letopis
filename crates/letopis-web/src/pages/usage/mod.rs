//! The usage page: `GET /usage?days=7|30|90` — what the
//! model calls cost and how many there were, per day: the month's spend
//! against the soft budget ([`month`]), the window's tiles, the two per-day
//! charts and the day table ([`period`]), the task+model list ([`models`])
//! and the API clients' call counts ([`clients`]). The data is the store's
//! `ModelCallStats::usage` read; the page changes nothing and holds
//! no item text — counts, tokens and cost only. `usage` or `call_spend`
//! failing is the plain 500, no partial page; a failing budget read says
//! "Could not read the budget." in the month part. The jobs part stands on
//! Home (`/#jobs`); no link back is needed.

use axum::Router;
use axum::extract::Extension;
use axum::extract::OriginalUri;
use axum::extract::Query;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Span;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use letopis_engine::budget::month_start;
use maud::{Markup, html};
use serde::Deserialize;

use crate::layout::{self, Ctx, Nav};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

mod clients;
mod models;
mod month;
mod period;
mod summary;
mod svg;

/// The usage page's route: `GET /usage?days=7|30|90`. It joins the `PROTECTED`
/// table like every page that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new().route("/usage", get(usage_page))
}

/// The `?days=` query, as plain text: [`summary::window_days`] decides — 7,
/// 30 or 90, anything else the default, never an error.
#[derive(Deserialize)]
struct UsageQuery {
    /// The window's length in days.
    days: Option<String>,
}

/// `GET /usage`: the window of the last `days` local days including today
/// (`until` the start of tomorrow in the user's zone) and the month's spend.
/// A failing `usage` or `call_spend` read is the plain 500
/// ([`internal_error`]) — no partial page.
async fn usage_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    OriginalUri(uri): OriginalUri,
    Query(params): Query<UsageQuery>,
) -> Response {
    // The request's own path and query: the nav's "Sensitive" toggle posts
    // back here with the window intact.
    let path = uri.path_and_query().map_or("/usage", |pq| pq.as_str());
    let days = summary::window_days(params.days.as_deref());
    let now = state.deps.clock.now();
    let tz = state.deps.clock.time_zone();
    let today = now.to_zoned_datetime(tz.clone()).date();
    let start = today
        .checked_sub(Span::new().days(i64::from(days - 1)))
        .unwrap_or(today);
    let since = match day_start(&tz, start) {
        Ok(at) => at,
        Err(error) => return internal_error("usage", &error),
    };
    let tomorrow = today.checked_add(Span::new().days(1)).unwrap_or(today);
    let until = match day_start(&tz, tomorrow) {
        Ok(at) => at,
        Err(error) => return internal_error("usage", &error),
    };
    let rows = match state.deps.store.usage(since, until, &tz).await {
        Ok(rows) => rows,
        Err(error) => return internal_error("usage", &error),
    };
    let spend = match state.deps.store.call_spend(month_start(now, &tz)).await {
        Ok(spend) => spend,
        Err(error) => return internal_error("usage", &error),
    };
    let budget = state.admin.monthly_budget_usd().await;
    let ctx = Ctx::from_current(&current, now, path);
    let days_list: Vec<Date> = (0..days)
        .map(|offset| {
            start
                .checked_add(Span::new().days(i64::from(offset)))
                .unwrap_or(start)
        })
        .collect();
    let usage = summary::summarize(&rows, &days_list);
    let client_calls = clients::counts(&state, since, until).await;
    let body = html! {
        h1 { "Usage" }
        (period_links(days))
        (month::section(&budget, &spend))
        (period::period(&usage))
        (models::section(&usage))
        (clients::section(&client_calls))
    };
    layout::page(&ctx, "Usage", Some(Nav::Usage), body).into_response()
}

/// The window row: 7, 30 and 90 days in the page's filter row (the CSS targets `nav.filters`). The
/// current window is `<strong aria-current="page">`, not a link; the other two are links,
/// and the separator sits only between them.
fn period_links(days: u32) -> Markup {
    html! {
        nav class="filters" aria-label="Period" {
            @for (index, window) in [7, 30, 90].iter().enumerate() {
                @if *window == days {
                    strong aria-current="page" { (window) " days" }
                } @else {
                    a href=(format!("/usage?days={window}")) { (window) " days" }
                }
                @if index < 2 {
                    " · "
                }
            }
        }
    }
}

/// The first instant of the local day `date` in `tz`: midnight. jiff resolves
/// a midnight inside a DST gap to the first valid instant of the day (the old 01:00/12:00/1970 fallbacks never fired), so an error here
/// is a date the zone cannot hold at all: the page's plain 500, never a
/// fallback instant.
fn day_start(tz: &TimeZone, date: Date) -> Result<Timestamp, jiff::Error> {
    tz.to_timestamp(Time::midnight().to_datetime(date))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A midnight the zone skips resolves to the first valid instant
    /// of the day — America/Santiago springs forward at midnight on
    /// 2026-09-06, so the first valid instant is 01:00 local (04:00 UTC) —
    /// never a fallback and never "now". An ordinary midnight is midnight.
    #[test]
    fn a_skipped_midnight_resolves_to_the_first_valid_instant() {
        use letopis_testkit::fixtures;
        let santiago = TimeZone::get("America/Santiago").unwrap();
        let at = day_start(&santiago, jiff::civil::date(2026, 9, 6)).unwrap();
        assert_eq!(at, fixtures::ts("2026-09-06T04:00:00Z"));
        let midnight = day_start(&TimeZone::UTC, jiff::civil::date(2026, 12, 8)).unwrap();
        assert_eq!(midnight, fixtures::ts("2026-12-08T00:00:00Z"));
    }
}
