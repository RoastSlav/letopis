//! `POST /v1/collect`: the collector's batch endpoint — the `collect` scope,
//! the batch rules, the 2 MiB body limit this route alone carries, and the call log.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use letopis_core::item::Sensitivity;
use letopis_core::passive::PassiveQuery;
use letopis_core::ports::{PassiveRepo, SettingsRepo};
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{Server, calls_to};

// The down-store test hooks the whole `Store` surface; these are only for it.
use letopis_api::ApiState;
use letopis_core::error::StoreError;
use letopis_testkit::{Hook, HookedStore, MemoryStore};
use std::sync::Arc;

/// One valid wire record: kind, key, and the rest as the collector sends them.
fn record(kind: &str, key: &str) -> Value {
    json!({
        "kind": kind,
        "key": key,
        "title": "A page",
        "location": "https://example.com/a",
        "text": "hello world",
        "at": "2023-11-14T22:00:00Z",
        "meta": { "source": "test" },
    })
}

/// A batch of `records` posted with this token; status and JSON body.
async fn post_collect(server: &Server, token: &str, records: &[Value]) -> (StatusCode, Value) {
    let body = json!({ "records": records });
    post_raw(server, token, body.to_string()).await
}

/// A raw string body posted to `/v1/collect` with this token ("" sends no token).
async fn post_raw(server: &Server, token: &str, body: String) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("http://{}/v1/collect", server.addr))
        .header(reqwest::header::CONTENT_TYPE, "application/json");
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let response = request.body(body).send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// 1. A `collect` client posts a batch: 200 with the counts, the records stored, the
///    same batch again all unchanged, and the call logged with the batch size.
#[tokio::test]
async fn collect_stores_a_batch_and_logs_the_call() {
    let server = Server::start(None).await;
    let collector = server.with_client("collector", "tok-c", &["collect"]).await;
    let batch = [
        record("visit", "v1"),
        record("file", "f1"),
        record("chat", "c1"),
    ];

    let (status, body) = post_collect(&server, "tok-c", &batch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "inserted": 3, "updated": 0, "unchanged": 0 }));
    assert_eq!(
        server
            .store
            .count_passive("collector", None, None)
            .await
            .unwrap(),
        3
    );

    let (status, body) = post_collect(&server, "tok-c", &batch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "inserted": 0, "updated": 0, "unchanged": 3 }));

    let logged = calls_to(&server.store, collector, "/v1/collect").await;
    assert_eq!(logged.len(), 2);
    assert!(logged.iter().all(|call| call.status == 200));
    assert!(logged.iter().all(|call| call.results == 3));

    // Passive records are stored sensitive, whatever the client sent.
    let found = server
        .store
        .search_passive(&PassiveQuery {
            words: vec!["hello".to_string()],
            limit: 50,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(found.len(), 3);
    assert!(
        found
            .iter()
            .all(|r| r.sensitivity == Sensitivity::Sensitive)
    );
}

/// 2. A client without the `collect` scope (read + write) is refused 403, logged once.
#[tokio::test]
async fn collect_refuses_a_client_without_the_scope() {
    let server = Server::start(None).await;
    let (status, body) = post_collect(&server, "tok-hermes", &[record("visit", "v1")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope collect");
    let logged = calls_to(&server.store, server.hermes, "/v1/collect").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, 403);
}

/// 3. An empty batch and a 501-record batch are both 400; nothing is stored.
#[tokio::test]
async fn collect_refuses_an_empty_and_an_overlong_batch() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let (status, body) = post_collect(&server, "tok-c", &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("records"),
        "{body}"
    );
    let many: Vec<Value> = (0..501)
        .map(|i| record("visit", &format!("k{i}")))
        .collect();
    let (status, body) = post_collect(&server, "tok-c", &many).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("records"),
        "{body}"
    );
    assert_eq!(
        server
            .store
            .count_passive("collector", None, None)
            .await
            .unwrap(),
        0
    );
}

/// 4. A bad field is a 400 naming the record index and field; a duplicate (kind, key)
///    in one batch names the second record.
#[tokio::test]
async fn collect_names_the_bad_field_and_the_duplicate() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;

    let mut batch = [
        record("visit", "v1"),
        record("visit", "v2"),
        record("visit", "v3"),
    ];
    batch[1]["at"] = json!("not-a-time");
    let (status, body) = post_collect(&server, "tok-c", &batch).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("records[1].at"),
        "{body}"
    );

    let batch = [record("bookmark", "v1"), record("visit", "v2")];
    let (status, body) = post_collect(&server, "tok-c", &batch).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("records[0].kind"),
        "{body}"
    );

    let batch = [
        record("visit", "same"),
        record("file", "same"),
        record("visit", "same"),
    ];
    let (status, body) = post_collect(&server, "tok-c", &batch).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("records[2]"),
        "{body}"
    );
    assert_eq!(
        server
            .store
            .count_passive("collector", None, None)
            .await
            .unwrap(),
        0
    );
}

/// 5. A 1.5 MiB batch (500 records of ~3,000 characters) is accepted on this route,
///    while another route still refuses a 300 KiB body.
#[tokio::test]
async fn collect_takes_a_large_batch_other_routes_refuse() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let batch: Vec<Value> = (0..500)
        .map(|i| {
            let mut r = record("visit", &format!("k{i}"));
            r["text"] = json!("word ".repeat(600));
            r
        })
        .collect();
    let body = json!({ "records": batch }).to_string();
    assert!(body.len() > 1024 * 1024, "the batch is over 1 MiB");
    assert!(
        body.len() <= 2 * 1024 * 1024,
        "and within the route's 2 MiB"
    );
    let (status, answer) = post_raw(&server, "tok-c", body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["inserted"], 500);

    let response = reqwest::Client::new()
        .post(format!("http://{}/v1/recall", server.addr))
        .bearer_auth("tok-c")
        .body("x".repeat(300 * 1024))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// 6. Authentication runs before the body is buffered: a caller without a token is
///    refused 401 even with a body over the route's 2 MiB limit — buffering first
///    would answer 413 before the token is ever read.
#[tokio::test]
async fn collect_authenticates_before_buffering_the_body() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let body = over_two_mib();
    let (status, _) = post_raw(&server, "", body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 6b. An authenticated `collect` client sending a body over the route's 2 MiB gets
///    413, and the call is logged with status 413.
#[tokio::test]
async fn collect_refuses_a_body_over_the_route_limit() {
    let server = Server::start(None).await;
    let collector = server.with_client("collector", "tok-c", &["collect"]).await;
    let (status, answer) = post_raw(&server, "tok-c", over_two_mib()).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(answer["error"], "request body too large");
    let logged = calls_to(&server.store, collector, "/v1/collect").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, 413);
}

/// A valid one-record batch padded past the route's 2 MiB limit (trailing JSON
/// whitespace is part of the body and counts towards it).
fn over_two_mib() -> String {
    format!(
        "{} {}",
        json!({ "records": [record("visit", "v1")] }),
        " ".repeat(3 * 1024 * 1024)
    )
}

/// 6c. Error text never repeats what the client sent: a bad kind and a malformed
///     body each answer 400 without echoing the offending value.
#[tokio::test]
async fn collect_errors_never_echo_client_content() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let (status, body) = post_collect(&server, "tok-c", &[record("secret-title-xyz", "k1")]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.to_string().contains("secret-title-xyz"), "{body}");
    let (status, body) = post_raw(
        &server,
        "tok-c",
        "{\"records\":\"secret-title-xyz\"}".to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.to_string().contains("secret-title-xyz"), "{body}");
}

/// A valid record with one field replaced.
fn with(field: &str, value: Value) -> Value {
    let mut r = record("visit", "k0");
    r[field] = value;
    r
}

/// 7. Every field limit is a 400 naming the record and the field: key empty and over
///    500, title over 500, location over 2000, text over 8000, meta not an object and
///    over 4 KiB.
#[tokio::test]
async fn collect_field_limits_are_each_a_400_naming_the_field() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let cases: [(&str, Value); 7] = [
        ("key", with("key", json!(""))),
        ("key", with("key", json!("x".repeat(501)))),
        ("title", with("title", json!("x".repeat(501)))),
        ("location", with("location", json!("x".repeat(2001)))),
        ("text", with("text", json!("x".repeat(8001)))),
        ("meta", with("meta", json!([1]))),
        ("meta", with("meta", json!({ "blob": "x".repeat(4096) }))),
    ];
    for (field, bad) in cases {
        let (status, body) = post_collect(&server, "tok-c", &[bad]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains(&format!("records[0].{field}")),
            "{field}: {body}"
        );
    }
}

/// 8. A GET on the collect route is a JSON 405, like every other wrong method.
#[tokio::test]
async fn collect_wrong_method_is_a_json_405() {
    let server = Server::start(None).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    let response = reqwest::Client::new()
        .get(format!("http://{}/v1/collect", server.addr))
        .bearer_auth("tok-c")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "method not allowed");
}

/// `GET /v1/collect/settings` with this token ("" sends no token); status and JSON body.
async fn get_settings(server: &Server, token: &str) -> (StatusCode, Value) {
    let mut request =
        reqwest::Client::new().get(format!("http://{}/v1/collect/settings", server.addr));
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// 9. The calling client's own stored section is served: 200 with its members, and the
///    call logged with the number of members returned.
#[tokio::test]
async fn settings_returns_the_callers_own_section() {
    let server = Server::start(None).await;
    let collector = server.with_client("laptop", "tok-l", &["collect"]).await;
    server
        .store
        .set_section(
            "collector",
            Some(json!({"laptop": {"firefox": {"keep_query": true}}})),
            "test",
            support::at(),
        )
        .await
        .unwrap();
    let (status, body) = get_settings(&server, "tok-l").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"firefox": {"keep_query": true}}));
    let logged = calls_to(&server.store, collector, "/v1/collect/settings").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].results, 1);
}

/// 10. A client without a section of its own gets 404 — the collector reads that as
///     "use my file".
#[tokio::test]
async fn settings_for_another_client_is_404() {
    let server = Server::start(None).await;
    server.with_client("laptop", "tok-l", &["collect"]).await;
    server
        .store
        .set_section(
            "collector",
            Some(json!({"desktop": {"firefox": {"keep_query": true}}})),
            "test",
            support::at(),
        )
        .await
        .unwrap();
    let (status, body) = get_settings(&server, "tok-l").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not found");
}

/// 11. A client without the `collect` scope is refused 403, like the batch route.
#[tokio::test]
async fn settings_needs_the_collect_scope() {
    let server = Server::start(None).await;
    let (status, body) = get_settings(&server, "tok-hermes").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope collect");
}

/// 12. A caller without a token is refused 401.
#[tokio::test]
async fn settings_needs_a_token() {
    let server = Server::start(None).await;
    let (status, _) = get_settings(&server, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 13. A POST on the settings route is a JSON 405.
#[tokio::test]
async fn settings_post_is_405() {
    let server = Server::start(None).await;
    server.with_client("laptop", "tok-l", &["collect"]).await;
    let response = reqwest::Client::new()
        .post(format!("http://{}/v1/collect/settings", server.addr))
        .bearer_auth("tok-l")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"], "method not allowed");
}

/// A store whose settings read always fails: the "could not read them" side. The auth
/// path still works over the inner memory store, so the route reaches `settings_all` and
/// must answer 500 — not the 404 that means "there is genuinely nothing".
fn down_store(store: Arc<MemoryStore>) -> Arc<HookedStore> {
    Arc::new(HookedStore::new(store, |name| match name {
        "api_client_by_token" | "record_api_call" | "api_calls" => Hook::Pass,
        _ => Hook::Fail(StoreError::Backend(
            "settings store is down in this test".into(),
        )),
    }))
}

/// 14. A store failure on the settings route is a 500, not a 404: the collector can tell
///     "no settings" (404, use my file) from "could not read them" (500).
#[tokio::test]
async fn settings_store_failure_is_500_not_404() {
    let server = Server::start(None).await;
    server.with_client("laptop", "tok-l", &["collect"]).await;
    let mut deps = server.deps.clone();
    deps.store = down_store(server.store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(letopis_api::serve(
        listener,
        ApiState::new(deps),
        std::future::pending(),
    ));
    let response = reqwest::Client::new()
        .get(format!("http://{addr}/v1/collect/settings"))
        .bearer_auth("tok-l")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    handle.abort();
}
