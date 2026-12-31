//! `check`, `banks` and `connect` against a fake Enable Banking server.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{Session, ValidBearer, client_for};
use jiff::Timestamp;
use letopis_finance::store::Store;
use letopis_finance::{FinancePlugin, FixedClock};
use serde_json::{Value, json};
use sqlx::Row;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW: &str = "2026-12-20T10:00:00Z";

async fn session_for(server: &MockServer) -> Session {
    let clock = Arc::new(FixedClock::new(NOW.parse().expect("time")));
    let plugin = FinancePlugin::with_provider(Arc::new(client_for(server)), clock);
    Session::start(plugin).await
}

async fn get_json(server: &MockServer, route: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(route))
        .and(ValidBearer)
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn banks_body() -> Value {
    json!({"aspsps": [
        {"name": "UniCredit Bulbank", "country": "BG", "maximum_consent_validity": 31_536_000},
        {"name": "DSK Bank", "country": "BG", "maximum_consent_validity": 7_776_000},
        {"name": "DSK Direct", "country": "BG"},
    ]})
}

#[tokio::test]
async fn check_reports_an_inactive_application_with_the_hint() {
    let server = MockServer::start().await;
    get_json(
        &server,
        "/application",
        json!({"name": "Mine", "environment": "PRODUCTION", "active": false,
               "countries": ["BG"], "redirect_urls": ["https://example.test/callback"]}),
    )
    .await;
    let mut s = session_for(&server).await;
    let result = s.run("check", &[]).await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let out = result.expect("check");
    assert!(out.contains("Active: no"), "{out}");
    assert!(out.contains("Control Panel"), "{out}");
    assert!(out.contains("PRODUCTION"), "{out}");
    assert!(out.contains("Redirect URL registered: yes"), "{out}");
}

#[tokio::test]
async fn banks_lists_sorted_names_with_consent_days() {
    let server = MockServer::start().await;
    get_json(&server, "/aspsps", banks_body()).await;
    let mut s = session_for(&server).await;
    let result = s.run("banks", &["BG"]).await;
    // The server is dropped before the result's own unwrap and the assert can
    // panic.
    drop(server);
    let out = result.expect("banks");
    let names: Vec<&str> = out.lines().collect();
    assert_eq!(
        names,
        [
            "DSK Bank (consent up to 90 days)",
            "DSK Direct",
            "UniCredit Bulbank (consent up to 365 days)"
        ]
    );
}

#[tokio::test]
async fn connect_stores_a_pending_state_and_prints_the_url() {
    let server = MockServer::start().await;
    get_json(&server, "/aspsps", banks_body()).await;
    Mock::given(method("POST"))
        .and(path("/auth"))
        .and(ValidBearer)
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"url": "https://bank.example.test/authorize?x=1"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut s = session_for(&server).await;
    let result = s.run("connect", &["dsk bank", "BG"]).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let out = result.expect("connect");
    assert!(
        out.contains("https://bank.example.test/authorize?x=1"),
        "{out}"
    );
    assert!(out.contains("letopis plugin run finance complete"), "{out}");

    let sent = requests
        .into_iter()
        .find(|r| r.url.path() == "/auth")
        .expect("auth call");
    let body: Value = serde_json::from_slice(&sent.body).expect("body");
    let state = body["state"].as_str().expect("state");
    assert_eq!(state.len(), 32);
    let now: Timestamp = NOW.parse().expect("time");
    let expected = now + jiff::SignedDuration::from_secs(7_776_000);
    assert_eq!(
        body["access"]["valid_until"].as_str().expect("valid_until"),
        expected.to_string()
    );
    assert_eq!(body["aspsp"]["name"], "DSK Bank");

    let store = Store::open(s.dir.path()).await.expect("store");
    let row = sqlx::query("SELECT aspsp, state FROM pending_auth")
        .fetch_one(store.pool())
        .await
        .expect("pending row");
    assert_eq!(row.get::<String, _>("aspsp"), "DSK Bank");
    assert_eq!(row.get::<String, _>("state"), state);
}

#[tokio::test]
async fn an_unknown_bank_lists_names_that_start_the_same_way() {
    let server = MockServer::start().await;
    get_json(&server, "/aspsps", banks_body()).await;
    let mut s = session_for(&server).await;
    let first = s.run("connect", &["DSK", "BG"]).await;
    let second = s.run("connect", &["Nowhere"]).await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let err = first.expect_err("unknown");
    assert!(
        err.contains("DSK Bank") && err.contains("DSK Direct"),
        "{err}"
    );
    let err = second.expect_err("unknown");
    assert!(err.contains("banks BG"), "{err}");
    let store = Store::open(s.dir.path()).await.expect("store");
    let n: i64 = sqlx::query("SELECT COUNT(*) AS n FROM pending_auth")
        .fetch_one(store.pool())
        .await
        .expect("count")
        .get("n");
    assert_eq!(n, 0);
}
