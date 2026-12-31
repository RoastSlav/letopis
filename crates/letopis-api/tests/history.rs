//! `GET /v1/history` and the MCP `letopis_history`: the saved passive history —
//! trusted clients only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use letopis_core::passive::NewPassiveRecord;
use letopis_core::passive::PassiveKind;
use letopis_core::ports::PassiveRepo;
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{Server, calls_to};

/// Seeds the two records the tests share: a visit and a chat, both matching "heat".
async fn seed(server: &Server) {
    server
        .store
        .upsert_passive(
            "collector",
            &[
                NewPassiveRecord {
                    kind: PassiveKind::Visit,
                    key: "v1".to_string(),
                    title: "Heat pumps".to_string(),
                    location: "https://example.com/heat-pumps".to_string(),
                    text: "about heat pumps".to_string(),
                    at: support::at(),
                    meta: json!({}),
                },
                NewPassiveRecord {
                    kind: PassiveKind::Chat,
                    key: "c1".to_string(),
                    title: "ChatGPT on proxmox".to_string(),
                    location: "chat:chatgpt".to_string(),
                    text: "asked about proxmox backups".to_string(),
                    at: support::at(),
                    meta: json!({}),
                },
            ],
            support::at(),
        )
        .await
        .unwrap();
}

/// `GET /v1/history?q=<query>` with this token; status and JSON body.
async fn get_history(server: &Server, token: &str, query: &str) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .get(format!("http://{}/v1/history?q={query}", server.addr))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// The id of the `scout` client, found through the store.
async fn scout_id(server: &Server) -> letopis_core::ids::ApiClientId {
    use letopis_core::api_client::token_hash;
    use letopis_core::ports::ApiClientRepo;
    server
        .store
        .api_client_by_token(&token_hash("tok-scout"))
        .await
        .unwrap()
        .unwrap()
        .id
}

/// 1. A trusted `read` client gets the records — kind, at, title, location, text — and
///    the call is logged with the count.
#[tokio::test]
async fn history_answers_records_to_a_trusted_client() {
    let server = Server::start(None).await;
    seed(&server).await;

    let (status, body) = get_history(&server, "tok-hermes", "heat").await;
    assert_eq!(status, StatusCode::OK);
    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 1, "{body}");
    assert_eq!(records[0]["kind"], json!("visit"));
    assert_eq!(records[0]["title"], json!("Heat pumps"));
    assert_eq!(
        records[0]["location"],
        json!("https://example.com/heat-pumps")
    );
    assert_eq!(records[0]["text"], json!("about heat pumps"));
    assert!(
        records[0]["at"].as_str().is_some(),
        "the record carries its day: {body}"
    );

    let logged = calls_to(&server.store, server.hermes, "/v1/history").await;
    assert_eq!(logged.len(), 1);
    assert_eq!((logged[0].status, logged[0].results), (200, 1));
}

/// 2. An untrusted client gets an empty list — not a 403, so it cannot probe what
///    exists; the call is logged with 0.
#[tokio::test]
async fn history_gives_an_untrusted_client_an_empty_list() {
    let server = Server::start(None).await;
    seed(&server).await;

    let (status, body) = get_history(&server, "tok-scout", "heat").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "records": [] }));
    let scout = scout_id(&server).await;
    let logged = calls_to(&server.store, scout, "/v1/history").await;
    assert_eq!((logged.len(), logged[0].results), (1, 0));
}

/// 3. A `collect`-only client is refused 403 naming the scope, logged once.
#[tokio::test]
async fn history_refuses_a_collect_only_client() {
    let server = Server::start(None).await;
    seed(&server).await;
    let collector = server
        .with_client("collector2", "tok-c2", &["collect"])
        .await;

    let (status, body) = get_history(&server, "tok-c2", "heat").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope read");
    let logged = calls_to(&server.store, collector, "/v1/history").await;
    assert_eq!((logged.len(), logged[0].status), (1, 403));
}

/// 4. An empty `q`, an unknown `kind` and a malformed `since` are 400s naming the rule.
#[tokio::test]
async fn history_refuses_bad_queries() {
    let server = Server::start(None).await;
    seed(&server).await;

    let cases = [
        ("", "query must be"),
        ("...", "query needs at least one letter or digit"),
        ("heat&kind=nope", "kind must be visit, file or chat"),
        ("heat&since=yesterday", "since"),
    ];
    for (query, expected) in cases {
        let (status, body) = get_history(&server, "tok-hermes", query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert!(
            body["error"].as_str().unwrap().contains(expected),
            "{query}: {body}"
        );
    }
}

/// 5. MCP `letopis_history` mirrors the route: a trusted client gets the dated lines,
///    an untrusted one the plain "nothing" answer (not an error), a bad query a tool
///    error; each is logged.
#[tokio::test]
async fn mcp_history_mirrors_the_route() {
    let server = Server::start(None).await;
    seed(&server).await;

    let mut hermes = server.ready("tok-hermes").await;
    let (error, text) = hermes
        .tool("letopis_history", json!({ "query": "heat" }))
        .await;
    assert!(!error, "{text}");
    assert!(
        text.contains("visit ") && text.contains("Heat pumps"),
        "the dated line: {text}"
    );
    let logged = calls_to(&server.store, server.hermes, "mcp:letopis_history").await;
    assert_eq!((logged.len(), logged[0].results), (1, 1));

    let mut scout = server.ready("tok-scout").await;
    let (error, text) = scout
        .tool("letopis_history", json!({ "query": "heat" }))
        .await;
    assert!(!error, "{text}");
    assert_eq!(text, "nothing in the saved history for that");

    let (error, text) = hermes
        .tool("letopis_history", json!({ "query": "  " }))
        .await;
    assert!(error);
    assert!(text.contains("query must be"), "{text}");
    let (error, text) = hermes
        .tool("letopis_history", json!({ "query": "..." }))
        .await;
    assert!(error);
    assert!(
        text.contains("query needs at least one letter or digit"),
        "{text}"
    );
}

/// 6. The limit over 25 matching records: none → the default 10, `limit=0` clamps to
///    1, `limit=50` clamps to 20.
#[tokio::test]
async fn history_clamps_the_limit() {
    let server = Server::start(None).await;
    let records: Vec<NewPassiveRecord> = (0..25)
        .map(|i| NewPassiveRecord {
            kind: PassiveKind::Visit,
            key: format!("v{i}"),
            title: format!("Heat page {i}"),
            location: format!("https://example.com/{i}"),
            text: "about heat".to_string(),
            at: support::at(),
            meta: json!({}),
        })
        .collect();
    server
        .store
        .upsert_passive("collector", &records, support::at())
        .await
        .unwrap();

    let (status, body) = get_history(&server, "tok-hermes", "heat").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["records"].as_array().unwrap().len(),
        10,
        "no limit means the default 10"
    );
    let (status, body) = get_history(&server, "tok-hermes", "heat&limit=0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["records"].as_array().unwrap().len(),
        1,
        "limit=0 clamps to 1"
    );
    let (status, body) = get_history(&server, "tok-hermes", "heat&limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["records"].as_array().unwrap().len(),
        20,
        "limit=50 clamps to 20"
    );
}
