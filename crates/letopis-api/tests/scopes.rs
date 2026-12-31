//! Client scopes: which routes and MCP tools a client may call.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use support::{Server, calls_to};

/// One request with this token; returns the status and the JSON body.
async fn call(server: &Server, method: Method, path: &str, token: &str) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .request(method, format!("http://{}{path}", server.addr))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

const ID: &str = "/v1/items/00000000-0000-0000-0000-000000000000";

/// Every current route with its method, by the scope it needs.
fn routes() -> Vec<(Method, &'static str, &'static str)> {
    vec![
        (Method::POST, "/v1/recall", "read"),
        (Method::GET, "/v1/search?q=x", "read"),
        (Method::GET, ID, "read"),
        (Method::GET, "/v1/upcoming", "read"),
        (Method::GET, "/v1/profile", "read"),
        (Method::GET, "/v1/pages", "read"),
        (Method::GET, "/v1/pages/me", "read"),
        (Method::POST, "/v1/captures", "write"),
        (
            Method::GET,
            "/v1/captures/00000000-0000-0000-0000-000000000000",
            "write",
        ),
        (Method::POST, "/v1/memory-writes", "write"),
        (Method::POST, "/v1/turns", "write"),
        (Method::POST, "/v1/sessions/end", "write"),
        (Method::GET, "/v1/history?q=x", "read"),
    ]
}

/// 1. A read-only client is refused a write with the scope named, and the refusal is logged
///    once as a 403; it can still search.
#[tokio::test]
async fn a_read_only_client_cannot_write_but_can_search() {
    let server = Server::start(None).await;
    let id = server.with_client("reader", "tok-r", &["read"]).await;
    let (status, body) = call(&server, Method::POST, "/v1/captures", "tok-r").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope write");
    let logged = calls_to(&server.store, id, "/v1/captures").await;
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, 403);
    let (status, _) = call(&server, Method::GET, "/v1/search?q=x", "tok-r").await;
    assert_eq!(status, StatusCode::OK);
}

/// 2. A write-only client is refused a read, but may read back a capture of its own (the
///    route answers, here 404 for an unknown id, not 403).
#[tokio::test]
async fn a_write_only_client_cannot_read() {
    let server = Server::start(None).await;
    server.with_client("writer", "tok-w", &["write"]).await;
    let (status, body) = call(&server, Method::GET, "/v1/search?q=x", "tok-w").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope read");
    let (status, _) = call(&server, Method::GET, routes()[8].1, "tok-w").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// 3. Every route is guarded by exactly the scope in the table: a client holding only the
///    other one is refused, one holding it is let through; a collect-only client is refused
///    everywhere but whoami and health.
#[tokio::test]
async fn every_route_needs_its_scope() {
    let server = Server::start(None).await;
    server.with_client("reader", "tok-r", &["read"]).await;
    server.with_client("writer", "tok-w", &["write"]).await;
    server.with_client("collector", "tok-c", &["collect"]).await;
    for (method, path, needs) in routes() {
        let (holder, other) = if needs == "read" {
            ("tok-r", "tok-w")
        } else {
            ("tok-w", "tok-r")
        };
        let (status, body) = call(&server, method.clone(), path, other).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body["error"], format!("forbidden: needs scope {needs}"));
        let (status, _) = call(&server, method.clone(), path, holder).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{method} {path}");
        let (status, _) = call(&server, method.clone(), path, "tok-c").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    for token in ["tok-c", "tok-r", "tok-w"] {
        let (status, _) = call(&server, Method::GET, "/v1/whoami", token).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _) = call(&server, Method::GET, "/v1/health", "tok-c").await;
    assert_eq!(status, StatusCode::OK);
}

/// 3b. The voice routes: a `voice` token is refused the read and collect
///    routes, each naming its scope; a read, collect or write token is refused both
///    voice routes; a caller without a token is 401.
#[tokio::test]
async fn the_voice_routes_need_the_voice_scope() {
    let server = Server::start(None).await;
    server.with_client("voice-only", "tok-v", &["voice"]).await;
    server.with_client("reader", "tok-r", &["read"]).await;
    server.with_client("writer", "tok-w", &["write"]).await;
    server.with_client("collector", "tok-c", &["collect"]).await;

    // The voice client is refused the other scopes' routes, each naming its scope.
    let (status, body) = call(&server, Method::GET, "/v1/search?q=x", "tok-v").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope read");
    let (status, body) = call(&server, Method::POST, "/v1/collect", "tok-v").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "forbidden: needs scope collect");

    // The other scopes are refused both voice routes.
    for token in ["tok-r", "tok-c", "tok-w"] {
        let (status, body) = call(&server, Method::POST, "/v1/voice", token).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(body["error"], "forbidden: needs scope voice");
        let (status, body) = call(
            &server,
            Method::GET,
            "/v1/voice/00000000-0000-0000-0000-000000000000",
            token,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(body["error"], "forbidden: needs scope voice");
    }

    // No token is 401 on both voice routes.
    let (status, _) = call(&server, Method::POST, "/v1/voice", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &server,
        Method::GET,
        "/v1/voice/00000000-0000-0000-0000-000000000000",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 4. Whoami lists the scopes, sorted.
#[tokio::test]
async fn whoami_lists_the_scopes() {
    let server = Server::start(None).await;
    server
        .with_client("fin", "tok-f", &["write", "plugin:finance", "read"])
        .await;
    let (_, body) = call(&server, Method::GET, "/v1/whoami", "tok-f").await;
    assert_eq!(body["scopes"], json!(["plugin:finance", "read", "write"]));
}

/// 5. MCP: a read-only client gets a tool error from the write tools (logged as a 403) and
///    still reads; a write-only client is refused the read tools; `tools/list` is the same.
#[tokio::test]
async fn mcp_tools_check_their_scope() {
    let server = Server::start(None).await;
    let reader = server.with_client("reader", "tok-r", &["read"]).await;
    server.with_client("writer", "tok-w", &["write"]).await;

    let mut mcp = server.ready("tok-r").await;
    let (error, text) = mcp.tool("letopis_remember", json!({ "text": "hi" })).await;
    assert!(error);
    assert_eq!(text, "forbidden: needs scope write");
    let (error, _) = mcp
        .tool(
            "letopis_capture_status",
            json!({ "id": "00000000-0000-0000-0000-000000000000" }),
        )
        .await;
    assert!(error);
    let rows = calls_to(&server.store, reader, "mcp:letopis_remember").await;
    assert_eq!((rows.len(), rows[0].status), (1, 403));
    let (error, _) = mcp.tool("letopis_profile", json!({})).await;
    assert!(!error);
    let listed = mcp.request("tools/list", json!({})).await;
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 10);

    let mut mcp = server.ready("tok-w").await;
    for tool in ["letopis_search", "letopis_profile", "letopis_upcoming"] {
        let (error, text) = mcp.tool(tool, json!({ "query": "x" })).await;
        assert!(error, "{tool}");
        assert_eq!(text, "forbidden: needs scope read");
    }
    let (error, _) = mcp.tool("letopis_remember", json!({ "text": "hi" })).await;
    assert!(!error);
}

/// 6. a wrong method on a route the client lacks the scope for is 405,
/// not 403 — the method fallback answers, the scope guard never runs, so the method
/// error is not hidden behind the scope error.
#[tokio::test]
async fn a_wrong_method_is_405_not_403_for_a_scoped_client() {
    let server = Server::start(None).await;
    server.with_client("reader", "tok-r", &["read"]).await;
    server.with_client("writer", "tok-w", &["write"]).await;
    let (status, body) = call(&server, Method::GET, "/v1/captures", "tok-r").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{body}");
    let (status, body) = call(&server, Method::POST, "/v1/search", "tok-w").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{body}");
}
