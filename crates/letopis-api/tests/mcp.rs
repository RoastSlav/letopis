//! The MCP server at `/mcp`: auth, the tool list, shutdown and the Host check, over a real
//! socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use support::{Mcp, Server};

/// 1. `initialize` without a token, or with a wrong one, is a 401; with the token it is 200
///    and carries an `Mcp-Session-Id` and the server's name.
#[tokio::test]
async fn initialize_needs_a_token_and_opens_a_session() {
    let server = Server::start(None).await;
    for token in ["", "nope"] {
        let (status, _, body) = server.client(token).post_raw(&Mcp::initialize_body()).await;
        assert_eq!(status, 401, "{token:?}");
        assert!(body.contains("unauthorized"));
    }
    let mut mcp = server.client("tok-hermes");
    let (status, headers, _) = mcp.post_raw(&Mcp::initialize_body()).await;
    assert_eq!(status, 200);
    assert!(headers.contains_key("mcp-session-id"));
    let info = mcp.initialize().await;
    assert_eq!(info["result"]["serverInfo"]["name"], "letopis");
    assert!(
        info["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("memory")
    );
}

/// 2. `tools/list` returns the ten tools.
#[tokio::test]
async fn tools_list_has_the_ten_tools() {
    let server = Server::start(None).await;
    let mut mcp = server.ready("tok-hermes").await;
    let answer = mcp.request("tools/list", json!({})).await;
    let mut names: Vec<&str> = answer["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "letopis_capture_status",
            "letopis_history",
            "letopis_item",
            "letopis_page",
            "letopis_plugin_call",
            "letopis_plugin_tools",
            "letopis_profile",
            "letopis_remember",
            "letopis_search",
            "letopis_upcoming",
        ]
    );
}

/// 3. A running server with an open event-stream GET stops within 2 seconds of the shutdown.
#[tokio::test]
async fn an_open_stream_does_not_hold_the_shutdown() {
    let mut server = Server::start(None).await;
    let mcp = server.ready("tok-hermes").await;
    let stream = reqwest::Client::new()
        .get(&mcp.url)
        .bearer_auth("tok-hermes")
        .header("accept", "text/event-stream")
        .header("mcp-session-id", mcp.session.clone().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);
    let started = Instant::now();
    server.shut_down();
    let handle = server.handle.take().unwrap();
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the server stops with the stream still open")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(stream);
}

/// 4. A request whose `Host` is not allowed is refused; `allowed_hosts` replaces the default
///    loopback names.
#[tokio::test]
async fn the_host_header_is_checked() {
    let server = Server::start(None).await;
    let post = |host: &'static str, addr: std::net::SocketAddr| async move {
        reqwest::Client::new()
            .post(format!("http://{addr}/mcp"))
            .bearer_auth("tok-hermes")
            .header("accept", "application/json, text/event-stream")
            .header("host", host)
            .json(&Mcp::initialize_body())
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(post("evil.example", server.addr).await, 403);
    assert_eq!(post("127.0.0.1:8790", server.addr).await, 200);

    let custom = Server::start(Some(vec!["letopis.test".into()])).await;
    assert_eq!(post("letopis.test", custom.addr).await, 200);
    assert_eq!(post("127.0.0.1", custom.addr).await, 403);
}
