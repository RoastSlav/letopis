//! The Enable Banking client: balances, transactions and error mapping (wiremock only).
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{APP_ID, TEST_PRIVATE_KEY, ValidBearer, client_for, ring_provider};
use jiff::Timestamp;
use letopis_finance::provider::{TxQuery, TxStatus};
use letopis_finance::{EnableBankingClient, FixedClock, JwtSigner, Provider, ProviderError};
use rust_decimal::Decimal;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture")
}

fn ok(name: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(fixture_text(name), "application/json")
}

fn dec(text: &str) -> Decimal {
    text.parse().expect("decimal")
}

#[tokio::test]
async fn balances_map_to_exact_signed_decimals() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/balances"))
        .and(ValidBearer)
        .respond_with(ok("balances.json"))
        .expect(1)
        .mount(&server)
        .await;
    let result = client_for(&server).balances("acc-1").await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let balances = result.expect("balances");
    assert_eq!(balances.len(), 2);
    assert_eq!(balances[0].kind_raw, "CLBD");
    assert_eq!(balances[0].amount, dec("1234.56"));
    assert_eq!(balances[0].currency, "BGN");
    assert_eq!(
        balances[0].reference_date,
        Some("2026-12-19".parse().expect("date"))
    );
    assert_eq!(balances[0].raw["name"], "Booked");
    assert_eq!(balances[1].amount, dec("-20.05"));
    assert_eq!(balances[1].reference_date, None);
}

#[tokio::test]
async fn a_debit_is_negative_a_credit_positive_and_ibans_are_hashed_and_masked_in_raw() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .respond_with(ok("transactions_page1.json"))
        .mount(&server)
        .await;
    let result = client_for(&server)
        .transactions("acc-1", TxQuery::default())
        .await;
    // The server is dropped before the result's own unwrap, the let-else's
    // panic and the asserts can unwind.
    drop(server);
    let page = result.expect("page");
    assert_eq!(page.continuation_key.as_deref(), Some("page-2-key"));
    let [debit, credit] = page.transactions.as_slice() else {
        panic!("two transactions");
    };
    assert_eq!(debit.amount, dec("-12.30"));
    assert_eq!(debit.currency, "BGN");
    assert_eq!(debit.status, TxStatus::Booked);
    assert_eq!(debit.entry_reference.as_deref(), Some("ref-1"));
    assert_eq!(
        debit.booking_date,
        Some("2026-12-18".parse().expect("date"))
    );
    assert_eq!(
        debit.transaction_date,
        Some("2026-12-17".parse().expect("date"))
    );
    assert_eq!(debit.counterparty.as_deref(), Some("Corner Shop"));
    assert_eq!(debit.description, "Card payment Shop 12");
    let hash = debit.counterparty_iban_hash.as_deref().expect("hash");
    assert_eq!(
        hash, "9e330f76a0752c4aef7e7911bb685438017ac51b7642a324c62e812b07b54dca",
        "sha256 of the IBAN"
    );
    assert_eq!(credit.amount, dec("100.00"));
    assert_eq!(credit.status, TxStatus::Pending);
    assert_eq!(credit.counterparty.as_deref(), Some("Employer Ltd"));
    assert_eq!(credit.description, "");
    // The same IBAN with spaces hashes like the one without.
    let spaced = credit.counterparty_iban_hash.as_deref().expect("hash");
    assert_eq!(spaced, hash, "spaces and case do not change the hash");
    let raw = debit.raw.to_string();
    assert!(
        !raw.contains("BG18RZBB91550123456789"),
        "creditor IBAN masked"
    );
    assert!(
        !raw.contains("BG80BNBG96611020345678"),
        "debtor IBAN masked"
    );
    assert_eq!(
        debit.raw["creditor_account"]["iban"],
        "BG18••••••••••••••6789"
    );
    assert_eq!(debit.raw["merchant_category_code"], "5411");
}

#[tokio::test]
async fn other_statuses_and_a_last_page_without_a_continuation_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .and(query_param("continuation_key", "page-2-key"))
        .respond_with(ok("transactions_page2.json"))
        .expect(1)
        .mount(&server)
        .await;
    let result = client_for(&server)
        .transactions(
            "acc-1",
            TxQuery {
                continuation_key: Some("page-2-key".into()),
                ..TxQuery::default()
            },
        )
        .await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let page = result.expect("page");
    assert_eq!(page.continuation_key, None);
    assert_eq!(page.transactions[0].status, TxStatus::Other);
    assert_eq!(page.transactions[0].amount, dec("-3.00"));
}

#[tokio::test]
async fn strategy_and_dates_are_sent_when_asked_and_only_then() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .and(query_param("strategy", "longest"))
        .and(query_param("date_from", "2026-01-01"))
        .and(query_param("date_to", "2026-12-19"))
        .and(query_param_is_missing("continuation_key"))
        .respond_with(ok("transactions_page2.json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .and(query_param_is_missing("strategy"))
        .and(query_param_is_missing("date_from"))
        .respond_with(ok("transactions_page2.json"))
        .expect(1)
        .mount(&server)
        .await;
    let client = client_for(&server);
    let asked = client
        .transactions(
            "acc-1",
            TxQuery {
                date_from: Some("2026-01-01".parse().expect("date")),
                date_to: Some("2026-12-19".parse().expect("date")),
                strategy: Some("longest".into()),
                continuation_key: None,
            },
        )
        .await;
    let plain = client.transactions("acc-1", TxQuery::default()).await;
    // The server is dropped before the results' own unwraps can panic.
    drop(server);
    asked.expect("asked");
    plain.expect("plain");
}

async fn error_for(template: ResponseTemplate) -> (ProviderError, String) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sessions/sess-SECRET-0001"))
        .respond_with(template)
        .mount(&server)
        .await;
    let result = client_for(&server).session("sess-SECRET-0001").await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let e = result.expect_err("an error");
    let shown = format!("{e} {e:?}");
    (e, shown)
}

fn status(code: u16) -> ResponseTemplate {
    ResponseTemplate::new(code)
}

#[tokio::test]
async fn http_statuses_map_to_the_documented_errors() {
    let (e, _) = error_for(status(429).insert_header("Retry-After", "120")).await;
    assert_eq!(
        e,
        ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(120))
        }
    );
    let (e, _) = error_for(status(429)).await;
    assert_eq!(e, ProviderError::RateLimited { retry_after: None });
    let (e, _) = error_for(status(401)).await;
    assert_eq!(e, ProviderError::CredentialsInvalid);
    let (e, _) = error_for(status(403)).await;
    assert_eq!(e, ProviderError::ApplicationInactive);
    let (e, _) = error_for(status(502)).await;
    assert!(matches!(e, ProviderError::Transient(_)));
    let (e, _) = error_for(status(408)).await;
    assert!(matches!(e, ProviderError::Transient(_)));
    let (e, shown) = error_for(status(422).set_body_json(serde_json::json!({
        "code": 422, "error": "WRONG_AUTHORIZATION_CODE", "message": "sess-SECRET-0001 no"
    })))
    .await;
    assert!(matches!(&e, ProviderError::Invalid(m) if m.contains("WRONG_AUTHORIZATION_CODE")));
    assert!(!shown.contains("sess-SECRET-0001"));
    let (e, _) = error_for(status(400).set_body_string("not json at all")).await;
    assert!(matches!(e, ProviderError::Invalid(_)));
}

#[tokio::test]
async fn session_error_codes_map_whatever_the_status_and_hold_no_body() {
    let (e, shown) = error_for(status(401).set_body_raw(
        fixture_text("error_expired_session.json"),
        "application/json",
    ))
    .await;
    assert_eq!(
        e,
        ProviderError::ConsentExpired,
        "a session code beats the 401"
    );
    assert!(!shown.contains("sess-SECRET-0001"));
    let (e, shown) = error_for(status(403).set_body_raw(
        fixture_text("error_revoked_session.json"),
        "application/json",
    ))
    .await;
    assert_eq!(
        e,
        ProviderError::ConsentRevoked,
        "`code` is read when `error` is absent"
    );
    assert!(!shown.contains("sess-SECRET-0001"));
    for code in ["CLOSED_SESSION", "SESSION_DOES_NOT_EXIST"] {
        let (e, _) = error_for(status(404).set_body_json(serde_json::json!({"error": code}))).await;
        assert_eq!(e, ProviderError::ConsentRevoked);
    }
    let (e, _) = error_for(
        status(400).set_body_json(serde_json::json!({"error": "ASPSP_RATE_LIMIT_EXCEEDED"})),
    )
    .await;
    assert_eq!(e, ProviderError::RateLimited { retry_after: None });
    let (e, _) =
        error_for(status(400).set_body_json(serde_json::json!({"error": "ASPSP_TIMEOUT"}))).await;
    assert!(matches!(e, ProviderError::Transient(_)));
}

#[tokio::test]
async fn no_error_shows_the_bearer_token_the_session_id_or_a_url() {
    // A success body in the wrong shape, an error status and a refused connection.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sessions/sess-SECRET-0001"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"status\": 5}"))
        .mount(&server)
        .await;
    let clock = Arc::new(FixedClock::new(
        Timestamp::from_second(1_800_000_000).expect("time"),
    ));
    let signer = Arc::new(JwtSigner::new(APP_ID, TEST_PRIVATE_KEY, clock).expect("key"));
    let token = signer.token().expect("token");
    ring_provider();
    let live = EnableBankingClient::new(server.uri().parse().expect("uri"), signer.clone())
        .expect("client");
    let shape = live.session("sess-SECRET-0001").await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let shape = shape.expect_err("shape");
    // A port nothing listens on: bind one, then let it go.
    let dead_base = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}", listener.local_addr().expect("addr"))
    };
    let dead = EnableBankingClient::new(dead_base.parse().expect("uri"), signer).expect("client");
    let refused = dead.session("sess-SECRET-0001").await.expect_err("refused");
    assert!(
        matches!(&refused, ProviderError::Transient(_)),
        "{refused:?}"
    );
    for e in [shape, refused] {
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains(&token), "token leaked: {shown}");
        assert!(
            !shown.contains("sess-SECRET-0001"),
            "session id leaked: {shown}"
        );
        assert!(!shown.contains("http"), "URL leaked: {shown}");
    }
}

#[tokio::test]
async fn account_identifiers_are_masked_anywhere_in_balance_and_transaction_raw() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/balances"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"balances": [{
                "balance_amount": {"amount": "1.00", "currency": "BGN"},
                "balance_type": "CLBD",
                "account_id": {"iban": "BG80BNBG96611020345678"}
            }]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"transactions": [{
            "transaction_amount": {"amount": "5.00", "currency": "BGN"},
            "credit_debit_indicator": "DBIT",
            "creditor_account": {"other": {"identification": "ACCOUNT-12345678", "scheme_name": "BBAN"}},
            "extra": [{"deep": {"iban": "DE89370400440532013000"}}]
        }, {
            "transaction_amount": {"amount": "5.00", "currency": "BGN"},
            "credit_debit_indicator": "CRDT",
            "debtor_account": {"iban": "BG18 RZBB 9155 0123 4567 89"}
        }]})))
        .mount(&server)
        .await;
    let client = client_for(&server);
    let balances = client.balances("acc-1").await;
    let page = client.transactions("acc-1", TxQuery::default()).await;
    // The server is dropped before the results' own unwraps and the asserts can
    // panic.
    drop(server);
    let balances = balances.expect("balances");
    assert_eq!(
        balances[0].raw["account_id"]["iban"],
        "BG80••••••••••••••5678"
    );
    let page = page.expect("page");
    let first = page.transactions[0].raw.to_string();
    assert!(!first.contains("ACCOUNT-12345678"), "{first}");
    assert!(!first.contains("DE89370400440532013000"), "{first}");
    assert_eq!(
        page.transactions[0].raw["creditor_account"]["other"]["identification"],
        "ACCO••••••••5678"
    );
    assert_eq!(
        page.transactions[1].raw["debtor_account"]["iban"],
        "BG18••••••••••••••6789"
    );
}

#[tokio::test]
async fn a_transaction_without_a_credit_debit_indicator_is_invalid() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/accounts/acc-1/transactions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"transactions": [{
                "transaction_amount": {"amount": "5.00", "currency": "BGN"}
            }]}),
        ))
        .mount(&server)
        .await;
    let result = client_for(&server)
        .transactions("acc-1", TxQuery::default())
        .await;
    // The server is dropped before the result's own unwrap and the assert can
    // panic.
    drop(server);
    let e = result.expect_err("no sign");
    assert!(matches!(e, ProviderError::Invalid(_)));
}

#[tokio::test]
async fn retry_after_is_capped_and_garbage_or_a_date_is_none() {
    let (e, _) = error_for(status(429).insert_header("Retry-After", "999999")).await;
    assert_eq!(
        e,
        ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(3600))
        }
    );
    for bad in ["soon", "Wed, 21 Oct 2026 07:28:00 GMT", "-5"] {
        let (e, _) = error_for(status(429).insert_header("Retry-After", bad)).await;
        assert_eq!(e, ProviderError::RateLimited { retry_after: None }, "{bad}");
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sessions/s1"))
        .respond_with(status(302).insert_header("Location", "/elsewhere"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/elsewhere"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": "AUTHORIZED"})),
        )
        .expect(0)
        .mount(&server)
        .await;
    let result = client_for(&server).session("s1").await;
    // The server is dropped before the result's own unwrap and the assert can
    // panic.
    drop(server);
    let e = result.expect_err("redirect");
    assert!(matches!(e, ProviderError::Invalid(_)));
}

#[tokio::test]
async fn a_stale_continuation_key_is_its_own_error() {
    let (e, _) = error_for(status(422).set_body_json(serde_json::json!({
        "code": 422, "error": "WRONG_CONTINUATION_KEY", "message": "stale"
    })))
    .await;
    assert_eq!(e, ProviderError::WrongContinuation);
}
