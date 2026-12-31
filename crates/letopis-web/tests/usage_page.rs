//! The usage page tests: the tiles and the per-day numbers over the
//! memory store's model calls, the window fallback, the month bar against the
//! fake admin's `budget.monthly_usd`, the unpriced call-out, the API clients'
//! counts with the 1000 cap, the escaping and the session gate.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::CONTENT_SECURITY_POLICY;
use axum::http::header::LOCATION;
use jiff::SignedDuration;
use jiff::Timestamp;
use letopis_core::api_client::token_hash;
use letopis_core::api_client::{ApiCall, ApiClient, default_scopes};
use letopis_core::error::StoreError;
use letopis_core::ids::ApiClientId;
use letopis_core::ids::RunId;
use letopis_core::item::Sensitivity;
use letopis_core::model::{Cost, ModelCall, Role, Usage};
use letopis_core::ports::ApiClientRepo;
use letopis_core::ports::Clock;
use letopis_core::ports::ModelCallLog;
use letopis_core::pricing::CostSource;
use letopis_testkit::fixtures;
use letopis_testkit::{Hook, HookedStore};
use std::sync::Arc;
use support::App;
use support::app;
use support::app_with_store;
use support::body_text;
use support::cookie_form;
use support::login;
use support::send;

/// The usage page for a session at `uri`.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// The markup between `from` and `to`, empty when `from` is not there.
fn between(page: &str, from: &str, to: &str) -> String {
    let rest = page.split_once(from).map_or("", |(_, rest)| rest);
    rest.split_once(to)
        .map_or(rest, |(head, _)| head)
        .to_string()
}

/// One request without a cookie.
fn request(method: Method, uri: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// One recorded model call.
fn call(
    at: Timestamp,
    role: Role,
    provider: &str,
    model: &str,
    ok: bool,
    usage: Option<Usage>,
    cost_source: Option<CostSource>,
) -> ModelCall {
    ModelCall {
        id: RunId::new().0,
        role,
        provider: provider.to_string(),
        model: model.to_string(),
        ok,
        error: None,
        usage,
        cost_source,
        duration_ms: 10,
        sensitivity: Sensitivity::Normal,
        at,
    }
}

/// Record a model call into the store the page reads.
async fn record(app: &App, call: ModelCall) {
    app.store.record(&call).await.expect("the call records");
}

/// Add a live API client and hand it back.
async fn add_client(app: &App, name: &str) -> ApiClient {
    let client = ApiClient {
        id: ApiClientId::new(),
        name: name.to_string(),
        trusted: false,
        scopes: default_scopes(),
        created_at: app.clock.now(),
        revoked_at: None,
    };
    app.store
        .add_api_client(&client, &token_hash(name))
        .await
        .expect("the client adds");
    client
}

/// Record one API call of `client` at `at`.
async fn record_call(app: &App, client: &ApiClient, at: Timestamp) {
    let call = ApiCall {
        client: client.id,
        at,
        endpoint: "/v1/items".to_string(),
        status: 200,
        results: 0,
    };
    app.store
        .record_api_call(&call)
        .await
        .expect("the call records");
}

/// The fake admin answering the soft budget `monthly_usd` in force.
fn budget_app(app: &App, monthly_usd: f64) {
    app.admin.set_monthly_budget(Ok(monthly_usd));
}

/// One answered call nothing could price this month: the
/// unpriced line the month part shows.
async fn record_unpriced(app: &App) {
    record(
        app,
        call(
            fixtures::ts("2026-12-08T09:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: Some(1),
                output_tokens: None,
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ),
    )
    .await;
}

/// 1. The window's tiles: calls with the failed count as its second
///    line, tokens, cost, subscription calls; the per-day table and the charts
///    stand beside them.
#[tokio::test]
async fn shows_tiles_for_the_window() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "test-model",
            true,
            Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cost: Cost::MicroUsd(2500),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T09:00:00Z"),
            Role::QuickPass,
            "litellm",
            "test-model",
            false,
            None,
            None,
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-07T10:00:00Z"),
            Role::Chat,
            "codex",
            "codex-model",
            true,
            Some(Usage {
                input_tokens: Some(3),
                output_tokens: Some(2),
                cost: Cost::Subscription,
            }),
            Some(CostSource::ProviderReported),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(
        text.contains("<span class=\"tile-num\">3</span> calls"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"tile-sub\">1 failed</span>"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"tile-num\">20</span> tokens"),
        "{text}"
    );
    assert!(text.contains("13 in / 7 out"), "{text}");
    assert!(
        text.contains("<span class=\"tile-num\">$0.0025</span> cost"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"tile-num\">1</span> subscription call</li>"),
        "{text}"
    );
    assert!(text.contains("By task and model"), "{text}");
    assert!(text.contains(">Filing</td>"), "{text}");
    assert!(text.contains("2026-12-08"), "{text}");
    assert!(
        text.contains("aria-label=\"Calls per day, 30 days, highest 2 calls, 1 failed on 2026-12-08, 3 calls in all, 1 of them failed\""),
        "{text}"
    );
}

/// 1b. Page order: "This month" stands above the long tables,
///    and the Per day table lists the newest day first.
#[tokio::test]
async fn the_month_stands_above_the_tables_and_per_day_is_newest_first() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(100),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-07T10:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(200),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    let mut last = 0;
    for heading in [
        "This month",
        "This period",
        "Cost per day",
        "Calls per day",
        "Per day",
        "By task and model",
        "API clients",
    ] {
        let at = text
            .find(heading)
            .unwrap_or_else(|| panic!("{heading} is missing: {text}"));
        assert!(at > last, "{heading} is out of order: {text}");
        last = at;
    }
    let per_day = &text[text.find("Per day").expect("the per day table")..];
    let today = per_day.find("2026-12-08").expect("today's row");
    let yesterday = per_day.find("2026-12-07").expect("yesterday's row");
    assert!(today < yesterday, "the newest day leads: {text}");
}

/// 2. The default window is 30 days; a bad `?days=` falls back to it, a 90-day
///    window reaches a call 44 days back.
#[tokio::test]
async fn the_default_window_is_30_days_and_a_bad_days_value_falls_back() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-10-25T10:00:00Z"),
            Role::Chat,
            "codex",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Free,
            }),
            Some(CostSource::Local),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    for uri in ["/usage", "/usage?days=x", "/usage?days=7"] {
        let text = page(&app, &token, uri).await;
        assert!(
            text.contains("No model calls in this period."),
            "{uri}: {text}"
        );
    }
    let text = page(&app, &token, "/usage?days=90").await;
    assert!(text.contains("1 call"), "{text}");
    assert!(!text.contains("No model calls in this period."), "{text}");
}

/// 3. The month bar: the spend so far against the budget in force as
///    `$X of $Y` large and one SVG bar with the mark at the budget; the
///    unpriced line with "Which ones" stands beside it (the
///    spend never depends on the budget setting being readable).
#[tokio::test]
async fn the_month_bar_shows_spend_of_budget() {
    let app = app().await;
    budget_app(&app, 20.0);
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(1_234_567),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record_unpriced(&app).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("$1.23 of $20.00"), "{text}");
    assert!(text.contains("<svg class=\"budget-chart\""), "{text}");
    assert!(
        text.contains("aria-label=\"Spent this month: $1.23 of $20.00.\""),
        "{text}"
    );
    assert!(!text.contains("<progress"), "{text}");
    assert!(text.contains("no known price"), "{text}");
    assert!(text.contains("the real sum is higher"), "{text}");
    assert!(
        text.contains("<a href=\"/usage?days=90#models\">Which ones</a>"),
        "{text}"
    );
    assert!(text.contains("This month"), "{text}");
}

/// 3b. A failing budget read: the budget is always above 0, so
///    "no budget" is only a failed read — the sum alone and "Could not read
///    the budget.", no bar — and the unpriced line still shows.
#[tokio::test]
async fn a_failed_budget_read_shows_only_the_sum() {
    let app = app().await;
    app.admin
        .set_monthly_budget(Err(letopis_core::ports::AdminError("boom".to_string())));
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(1_234_567),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record_unpriced(&app).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("$1.23"), "{text}");
    assert!(!text.contains("of $20.00"), "{text}");
    assert!(text.contains("Could not read the budget."), "{text}");
    assert!(!text.contains("<svg class=\"budget-chart\""), "{text}");
    assert!(!text.contains("Close to the budget"), "{text}");
    assert!(!text.contains("over the budget"), "{text}");
    assert!(text.contains("1 call has no known price"), "{text}");
}

/// 3c. Spend over the budget: the words "$0.73 over the budget", not
///    only a full bar.
#[tokio::test]
async fn spend_over_the_budget_says_by_how_much() {
    let app = app().await;
    budget_app(&app, 0.5);
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(1_234_567),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record_unpriced(&app).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("$1.23 of $0.50"), "{text}");
    assert!(text.contains("$0.73 over the budget"), "{text}");
    assert!(
        text.contains("aria-label=\"Spent this month: $1.23 of $0.50, $0.73 over the budget.\""),
        "{text}"
    );
    assert!(text.contains("no known price"), "{text}");
}

/// 3c-b. Budget rounding: a budget of 8.2 and a
///       spend of exactly $8.20 is not over the budget — the budget rounds to
///       micro-USD before the comparison, not truncates — and 100 % is close,
///       never over.
#[tokio::test]
async fn a_spend_equal_to_the_rounded_budget_is_not_over() {
    let app = app().await;
    budget_app(&app, 8.2);
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(8_200_000),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("$8.20 of $8.20"), "{text}");
    assert!(!text.contains("over the budget"), "{text}");
}

/// 3c-c. The exact edges: at least 80 % and
///        at most 100 % is close, above 100 % is over — 79 % says nothing
///        extra, 80 % and 100 % say "Close to the budget", 101 % says the sum
///        over the budget.
#[tokio::test]
async fn under_near_and_over_the_budget_say_so() {
    // (spend micro-USD, the state's word, the aria-label the bar carries,
    // the mark rect's x — Under, at and over the budget the
    // whole rect stays inside the bar)
    let cases: [(u64, &str, &str, &str); 6] = [
        (
            790_000,
            "",
            "aria-label=\"Spent this month: $0.79 of $1.00.\"",
            "99.00",
        ),
        // The edge just under 80 % — the head rounds to "$0.80", the
        // state stays away.
        (
            799_900,
            "",
            "aria-label=\"Spent this month: $0.80 of $1.00.\"",
            "99.00",
        ),
        (
            800_000,
            "Close to the budget",
            "aria-label=\"Spent this month: $0.80 of $1.00, close to the budget.\"",
            "99.00",
        ),
        (
            1_000_000,
            "Close to the budget",
            "aria-label=\"Spent this month: $1.00 of $1.00, close to the budget.\"",
            "99.00",
        ),
        (
            1_004_000,
            "$0.0040 over the budget",
            "aria-label=\"Spent this month: $1.00 of $1.00, $0.0040 over the budget.\"",
            "99.00",
        ),
        (
            1_010_000,
            "$0.01 over the budget",
            "aria-label=\"Spent this month: $1.01 of $1.00, $0.01 over the budget.\"",
            "98.51",
        ),
    ];
    for (micro_usd, state, label, mark_x) in cases {
        let app = app().await;
        budget_app(&app, 1.0);
        record(
            &app,
            call(
                fixtures::ts("2026-12-08T08:00:00Z"),
                Role::QuickPass,
                "litellm",
                "m",
                true,
                Some(Usage {
                    input_tokens: None,
                    output_tokens: None,
                    cost: Cost::MicroUsd(micro_usd),
                }),
                Some(CostSource::Litellm),
            ),
        )
        .await;
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token, "/usage").await;
        assert!(text.contains(label), "{micro_usd}: {text}");
        assert_eq!(
            text.contains("Close to the budget"),
            state == "Close to the budget",
            "{micro_usd}: {text}"
        );
        // The over words read the difference through the page's own
        // cost_text — "$0.0040 over the budget" under half a cent of a dollar
        // lost to rounding.
        if state.ends_with("over the budget") {
            assert!(text.contains(state), "{micro_usd}: {text}");
        } else {
            assert!(!text.contains("over the budget"), "{micro_usd}: {text}");
        }
        assert!(
            text.contains("<svg class=\"budget-chart\""),
            "{micro_usd}: {text}"
        );
        assert!(
            text.contains(&format!("<rect class=\"budget-mark\" x=\"{mark_x}\"")),
            "{micro_usd}: {text}"
        );
    }
}

/// 3d. A window whose cost is all zero says so in words instead of an empty
///     chart; the calls chart still draws.
#[tokio::test]
async fn an_all_zero_cost_chart_says_so_in_words() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Free,
            }),
            Some(CostSource::Local),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("No cost in this period."), "{text}");
    assert_eq!(text.matches("<figure").count(), 1, "{text}");
}

/// 3e. The day table stands in its closed `<details>` and holds every day of
///     the window — the charts' full text version: the header plus
///     one row per day, the days without calls among them.
#[tokio::test]
async fn the_day_table_holds_every_day() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(100),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    // Closed: the marker itself carries no `open` attribute.
    let details = between(&text, "<details class=\"day-details\">", "</details>");
    assert_eq!(
        details.matches("<tr role=\"row\">").count(),
        31,
        "{details}"
    );
    assert!(details.contains("2026-11-09"), "{details}");
    assert!(details.contains("2026-12-08"), "{details}");
}

/// 3f. The sum reads the same in all four places: the tile, the day
///     table, the caption and the label — the same `fmt` functions.
#[tokio::test]
async fn the_sum_reads_the_same_everywhere() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(2500),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(
        text.contains("<span class=\"tile-num\">$0.0025</span> cost"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Cost\" class=\"list-num\">$0.0025</td>"),
        "{text}"
    );
    assert!(text.contains("Highest: $0.0025 on 2026-12-08"), "{text}");
    // The guide under a dollar reads "$0.005", never "0" — the guide
    // of 5000 micro-USD stands at the chart's left.
    assert!(
        text.contains(
            "<div class=\"chart-scale\" aria-hidden=\"true\"><span>$0.005</span><span>0</span></div>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "aria-label=\"Cost per day, 30 days, highest $0.0025 on 2026-12-08, $0.0025 in all\""
        ),
        "{text}"
    );
}

/// 3g. One number, one look: the calls of the highest day read
///     "1,234" in caption, label, `<title>`, tile and table — the same
///     thousands separators everywhere.
#[tokio::test]
async fn the_highest_days_calls_read_the_same_everywhere() {
    let app = app().await;
    for _ in 0..1234u32 {
        record(
            &app,
            call(
                fixtures::ts("2026-12-08T08:00:00Z"),
                Role::QuickPass,
                "litellm",
                "m",
                true,
                Some(Usage {
                    input_tokens: None,
                    output_tokens: None,
                    cost: Cost::Free,
                }),
                Some(CostSource::Local),
            ),
        )
        .await;
    }
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    // The caption and the label.
    assert!(
        text.contains("Highest: 1,234 calls on 2026-12-08"),
        "{text}"
    );
    assert!(
        text.contains("highest 1,234 calls on 2026-12-08, 1,234 calls in all"),
        "{text}"
    );
    // The bar's title and the chart's guide.
    assert!(
        text.contains("<title>2026-12-08: 1,234 calls</title>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<div class=\"chart-scale\" aria-hidden=\"true\"><span>2,000</span><span>0</span></div>"
        ),
        "{text}"
    );
    // The tile and the day table.
    assert!(
        text.contains("<span class=\"tile-num\">1,234</span> calls"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Calls\" class=\"list-num\">1,234</td>"),
        "{text}"
    );
}

/// 5. An answered unpriced call: "N calls have no known price, so the
///    real sum is higher." with "Which ones" to the model table.
#[tokio::test]
async fn unpriced_calls_are_called_out() {
    let app = app().await;
    budget_app(&app, 20.0);
    record_unpriced(&app).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("1 call has no known price"), "{text}");
    assert!(text.contains("the real sum is higher"), "{text}");
    assert!(
        text.contains("<a href=\"/usage?days=90#models\">Which ones</a>"),
        "{text}"
    );
}

/// 5b. The singular forms and the number columns: the tiles read
///     "1 failed" and "1 subscription call", the month line "1 call has no
///     known price", the table numbers read with thousands separators and
///     carry the list component's number role on their `th` and `td`.
#[tokio::test]
async fn the_singular_forms_and_number_columns_read_right() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: Some(1234),
                output_tokens: Some(56),
                cost: Cost::Subscription,
            }),
            Some(CostSource::ProviderReported),
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:30:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            false,
            None,
            None,
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T09:00:00Z"),
            Role::Chat,
            "codex",
            "codex-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(
        text.contains("<span class=\"tile-num\">3</span> calls"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"tile-sub\">1 failed</span>"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"tile-num\">1</span> subscription call</li>"),
        "{text}"
    );
    assert!(text.contains("1 call has no known price"), "{text}");
    assert!(
        text.contains("<span class=\"tile-num\">1,290</span> tokens"),
        "{text}"
    );
    assert!(text.contains("1,234 in / 56 out"), "{text}");
    assert!(
        text.contains("<th role=\"columnheader\" scope=\"col\" class=\"list-num\">Calls</th>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Tokens\" class=\"list-num\">1,234 in / 56 out</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Calls\" class=\"list-num\">3</td>"),
        "{text}"
    );
}

/// 5d. A zero tile is left out: one failed call with no usage — the
///     calls tile stands with its failed line, and the tokens, cost and
///     subscription tiles stay away.
#[tokio::test]
async fn a_zero_tile_is_left_out() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            false,
            None,
            None,
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    let tiles = between(&text, "<ul class=\"tiles\">", "</ul>");
    assert_eq!(tiles.matches("<li>").count(), 1, "{tiles}");
    assert!(
        tiles.contains(
            "<span class=\"tile-num\">1</span> call<span class=\"tile-sub\">1 failed</span>"
        ),
        "{tiles}"
    );
    assert!(
        tiles.contains("<span class=\"tile-sub\">1 failed</span>"),
        "{tiles}"
    );
    assert!(!tiles.contains("tokens"), "{tiles}");
    assert!(!tiles.contains("cost"), "{tiles}");
    assert!(!tiles.contains("subscription"), "{tiles}");
}

/// 5e. The cost cell says why there is no sum: the sum with "N
///     without price" beside it, "in subscription", "no price" and "$0.00" —
///     the biggest cost first.
#[tokio::test]
async fn the_cost_cell_says_why_there_is_no_sum() {
    let app = app().await;
    // The priced model: $5.00 plus one call nothing could price.
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "priced-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(5_000_000),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:30:00Z"),
            Role::QuickPass,
            "litellm",
            "priced-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ),
    )
    .await;
    // The subscription model: covered, never priced — and a second one with
    // three calls, to prove the tie-break by calls.
    for minute in 0..3u32 {
        record(
            &app,
            call(
                fixtures::ts("2026-12-08T09:00:00Z") + SignedDuration::from_mins(i64::from(minute)),
                Role::QuickPass,
                "litellm",
                "subbed-zmany",
                true,
                Some(Usage {
                    input_tokens: None,
                    output_tokens: None,
                    cost: Cost::Subscription,
                }),
                Some(CostSource::ProviderReported),
            ),
        )
        .await;
    }
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T09:00:00Z"),
            Role::QuickPass,
            "litellm",
            "subbed-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Subscription,
            }),
            Some(CostSource::ProviderReported),
        ),
    )
    .await;
    // The unpriced model: answered, nothing could price it.
    record_unpriced_model(&app).await;
    // The free model: nothing to count.
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T09:30:00Z"),
            Role::QuickPass,
            "litellm",
            "free-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Free,
            }),
            Some(CostSource::Local),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("$5.00 · 1 without price"), "{text}");
    assert!(text.contains("in subscription"), "{text}");
    assert!(text.contains("no price"), "{text}");
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Cost\" class=\"list-num\">$0.00</td>"),
        "{text}"
    );
    // Sorted by cost, then calls: the $5.00 model stands first, and the
    // tie-break by calls puts the three-call subscription model before the
    // one-call one. The name sorts after "subbed-model", so a stable
    // order without the tie-break would put the one-call row first and fail.
    let priced = text.find("priced-model").expect("the priced row");
    let subbed = text.find("subbed-model").expect("the subbed row");
    let free = text.find("free-model").expect("the free row");
    assert!(priced < subbed, "{text}");
    assert!(priced < free, "{text}");
    let many = text.find("subbed-zmany").expect("the many row");
    assert!(many < subbed, "{text}");
    // The provider stands on the model's own line after " · ".
    assert!(
        text.contains("priced-model · <span class=\"model-provider\">litellm</span>"),
        "{text}"
    );
}

/// One unpriced model of its own (the 5e test's "no price" row).
async fn record_unpriced_model(app: &App) {
    record(
        app,
        call(
            fixtures::ts("2026-12-08T09:15:00Z"),
            Role::QuickPass,
            "litellm",
            "unpriced-model",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ),
    )
    .await;
}

/// 5c. The window row: a `nav.filters` row
///     where the current window is `<strong aria-current="page">` with no
///     `href`, the other two are links, and the separator sits only between
///     them.
#[tokio::test]
async fn the_period_links_are_a_nav_with_the_current_marked() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(
        text.contains("<nav class=\"filters\" aria-label=\"Period\">"),
        "{text}"
    );
    assert!(
        text.contains("<strong aria-current=\"page\">30 days</strong>"),
        "{text}"
    );
    assert!(!text.contains("href=\"/usage?days=30\""), "{text}");
    assert!(
        text.contains("7 days</a> · <strong aria-current=\"page\">30 days</strong> · <a href=\"/usage?days=90\">90 days</a>"),
        "{text}"
    );
    assert!(!text.contains("90 days</a> ·"), "{text}");
}

/// 6. A window with no calls says so in words — no charts, no tables (the
///    frame's icons stand outside `main`). The month's budget bar is
///    not a chart: what stands away is the window's charts.
#[tokio::test]
async fn a_window_with_no_calls_says_so() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("No model calls in this period."), "{text}");
    let main = text
        .split_once("<main ")
        .map(|(_, rest)| rest.split_once("</main>").map_or(rest, |(main, _)| main))
        .unwrap_or(text.as_str());
    assert!(!main.contains("<svg class=\"chart\""), "{text}");
    assert!(!main.contains("list-wrap"), "{text}");
}

/// 7. The API clients' counts: 1001 calls inside the window show "1000+" (the
///    read's cap), two show "2", one only outside the window shows "0".
#[tokio::test]
async fn api_calls_are_counted_per_client_and_capped_with_a_marker() {
    let app = app().await;
    let busy = add_client(&app, "busy").await;
    let quiet = add_client(&app, "quiet").await;
    let idle = add_client(&app, "idle").await;
    for minute in 0..1001u32 {
        record_call(
            &app,
            &busy,
            app.clock.now() - SignedDuration::from_mins(i64::from(minute)),
        )
        .await;
    }
    record_call(&app, &quiet, app.clock.now() - SignedDuration::from_mins(5)).await;
    record_call(&app, &quiet, app.clock.now() - SignedDuration::from_mins(6)).await;
    record_call(&app, &idle, fixtures::ts("2026-10-25T10:00:00Z")).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("1000+"), "{text}");
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Calls in the window\" class=\"list-num\">2</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Calls in the window\" class=\"list-num\">0</td>"
        ),
        "{text}"
    );
    assert!(text.contains("API clients"), "{text}");
}

/// 8. No inline style and no inline script; the CSP header stays the app's.
#[tokio::test]
async fn the_response_has_no_inline_style_or_script() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "m",
            true,
            Some(Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::MicroUsd(100),
            }),
            Some(CostSource::Litellm),
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::GET, "/usage", "")).await;
    assert_eq!(
        response.headers()[CONTENT_SECURITY_POLICY],
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
    );
    let text = body_text(response).await;
    assert!(!text.contains("style="), "{text}");
    assert_eq!(text.matches("<script").count(), 1, "{text}");
    assert!(text.contains("<script src=\"/static/app.js\""), "{text}");
    assert!(text.contains("<svg"), "{text}");
}

/// 9. Provider and model names are third-party text: escaped, never markup.
#[tokio::test]
async fn provider_and_model_names_are_escaped() {
    let app = app().await;
    record(
        &app,
        call(
            fixtures::ts("2026-12-08T08:00:00Z"),
            Role::QuickPass,
            "litellm",
            "<img onerror=x>",
            true,
            None,
            None,
        ),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(text.contains("&lt;img onerror=x&gt;"), "{text}");
    assert!(!text.contains("<img onerror"), "{text}");
}

/// 10. The page needs a session: without a cookie, the redirect to the login.
#[tokio::test]
async fn the_page_needs_a_session() {
    let app = app().await;
    let response = send(&app.router, request(Method::GET, "/usage")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/login")
    );
}

/// 11. The nav entry: the settings area's row carries the page's own link,
///    current.
#[tokio::test]
async fn the_nav_entry_is_there() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/usage").await;
    assert!(
        text.contains("<a href=\"/usage\" aria-current=\"page\">"),
        "{text}"
    );
}

/// 12. The hooked store's failure never reaches the page: a failing
///    `usage` read is the plain 500 without the store's text; the same page with
///    the hook passing is 200. The auth stays on `app.store`, so the session
///    logs in as usual.
#[tokio::test]
async fn a_failing_usage_read_is_the_plain_500_and_passing_is_200() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let down = app_with_store(
        &app,
        Arc::new(HookedStore::new(app.store.clone(), |name| {
            if name == "usage" {
                Hook::Fail(StoreError::Backend("usage is down in this test".into()))
            } else {
                Hook::Pass
            }
        })),
    );
    let response = send(&down.router, cookie_form(&token, Method::GET, "/usage", "")).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let text = body_text(response).await;
    assert!(!text.contains("usage is down in this test"), "{text}");
    let up = app_with_store(
        &app,
        Arc::new(HookedStore::new(app.store.clone(), |_| Hook::Pass)),
    );
    let response = send(&up.router, cookie_form(&token, Method::GET, "/usage", "")).await;
    assert_eq!(response.status(), StatusCode::OK);
}
