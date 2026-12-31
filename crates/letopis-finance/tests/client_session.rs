//! The Enable Banking client: application, banks, consent, sessions (wiremock, no real calls).
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use common::{ValidBearer, client_for};
use jiff::Timestamp;
use letopis_finance::Provider;
use letopis_finance::provider::AuthRequest;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> Value {
    let text = std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture");
    serde_json::from_str(&text).expect("fixture json")
}

fn ok(name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(fixture(name))
}

const IBAN_MASKED: &str = "BG80••••••••••••••5678";

#[tokio::test]
async fn application_maps_active_environment_and_redirects_with_a_bearer_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/application"))
        .and(ValidBearer)
        .respond_with(ok("application.json"))
        .expect(1)
        .mount(&server)
        .await;
    let result = client_for(&server).application().await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let app = result.expect("application");
    assert!(app.active);
    assert_eq!(app.environment, "PRODUCTION");
    assert_eq!(app.redirect_urls, ["https://example.test/callback"]);
    assert_eq!(app.countries, ["BG", "DE"]);
}

#[tokio::test]
async fn aspsps_sends_the_country_and_maps_names_and_consent_length() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/aspsps"))
        .and(query_param("country", "BG"))
        .and(ValidBearer)
        .respond_with(ok("aspsps.json"))
        .expect(1)
        .mount(&server)
        .await;
    let result = client_for(&server).aspsps("BG").await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let banks = result.expect("aspsps");
    assert_eq!(banks.len(), 2);
    assert_eq!(banks[0].name, "Example Bank");
    assert_eq!(banks[0].country, "BG");
    assert_eq!(banks[0].max_consent_secs, Some(15_552_000));
    assert_eq!(banks[1].max_consent_secs, None);
}

#[tokio::test]
async fn start_auth_sends_the_documented_body_and_returns_the_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth"))
        .and(ValidBearer)
        .respond_with(ok("auth.json"))
        .expect(1)
        .mount(&server)
        .await;
    let valid_until: Timestamp = "2027-03-01T10:00:00Z".parse().expect("time");
    let result = client_for(&server)
        .start_auth(AuthRequest {
            institution: "Example Bank".into(),
            country: "BG".into(),
            redirect_url: "https://example.test/callback".into(),
            state: "state-1".into(),
            valid_until,
        })
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let start = result.expect("auth");
    assert_eq!(start.url, "https://bank.example.test/authorize?x=1");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("json body");
    assert_eq!(
        body,
        json!({
            "access": {"valid_until": "2027-03-01T10:00:00Z"},
            "aspsp": {"name": "Example Bank", "country": "BG"},
            "state": "state-1",
            "redirect_url": "https://example.test/callback",
            "psu_type": "personal",
        })
    );
}

#[tokio::test]
async fn create_session_maps_accounts_with_masked_iban_and_hash() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/sessions"))
        .and(ValidBearer)
        .respond_with(ok("session_created.json"))
        .expect(1)
        .mount(&server)
        .await;
    let result = client_for(&server).create_session("the-code").await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let info = result.expect("session");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("json body");
    assert_eq!(body, json!({"code": "the-code"}));
    assert_eq!(info.session_id, "sess-SECRET-0001");
    assert_eq!(
        info.valid_until,
        Some("2027-03-01T10:00:00Z".parse().expect("time"))
    );
    assert_eq!(info.accounts.len(), 2);
    let a = &info.accounts[0];
    assert_eq!(a.uid, "acc-uid-1");
    assert_eq!(a.iban_masked.as_deref(), Some(IBAN_MASKED));
    assert_eq!(
        a.iban_hash.as_deref(),
        Some("69835a1db7caab4751bdac114dee6053f7f2103150bbc7036bbed819d0ffab72")
    );
    assert_eq!(a.identification_hash.as_deref(), Some("idhash-1"));
    assert_eq!(a.kind_raw.as_deref(), Some("CACC"));
    assert_eq!(a.name.as_deref(), Some("Main account"));
    let other = &info.accounts[1];
    assert_eq!(other.iban_masked, None, "an `other` identifier has no IBAN");
    assert_eq!(other.iban_hash, None);
}

#[tokio::test]
async fn session_maps_status_and_account_ids_and_delete_and_details_work() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sessions/sess-1"))
        .and(ValidBearer)
        .respond_with(ok("session.json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/sessions/sess-1"))
        .and(ValidBearer)
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-uid-1/details"))
        .and(ValidBearer)
        .respond_with(ok("account_details.json"))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let status = client.session("sess-1").await;
    let deleted = client.delete_session("sess-1").await;
    let account = client.account_details("acc-uid-1").await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let status = status.expect("status");
    assert_eq!(status.status, "AUTHORIZED");
    assert_eq!(status.account_uids, ["acc-uid-1"]);
    assert!(status.valid_until.is_some());
    deleted.expect("deleted");
    let account = account.expect("details");
    assert_eq!(account.iban_masked.as_deref(), Some(IBAN_MASKED));
}

#[tokio::test]
async fn session_ids_urls_and_states_never_show_in_debug() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/sessions"))
        .respond_with(ok("session_created.json"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth"))
        .respond_with(ok("auth.json"))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let info = client.create_session("c").await;
    let request = AuthRequest {
        institution: "Example Bank".into(),
        country: "BG".into(),
        redirect_url: "https://example.test/callback".into(),
        state: "state-SECRET-77".into(),
        valid_until: "2027-03-01T10:00:00Z".parse().expect("time"),
    };
    let start = client.start_auth(request.clone()).await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let info = info.expect("session");
    let start = start.expect("auth");
    let shown = format!("{info:?} {start:?} {request:?}");
    assert!(!shown.contains("sess-SECRET-0001"), "{shown}");
    assert!(!shown.contains("bank.example.test"), "{shown}");
    assert!(!shown.contains("state-SECRET-77"), "{shown}");
    assert!(shown.contains("<redacted>"));
}
