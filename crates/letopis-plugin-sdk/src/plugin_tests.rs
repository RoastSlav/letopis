//! Unit tests for how [`serve`] ends when the host stops reading.

use std::time::Instant;

use tokio::io::{AsyncWriteExt, duplex};

use super::*;
use crate::protocol::{METHOD_TOOL_CALL, Request};

struct Big;

#[async_trait]
impl Plugin for Big {
    async fn initialize(
        &mut self,
        init: InitializeParams,
        _host: HostHandle,
    ) -> Result<Info, PluginError> {
        Ok(Info {
            name: init.plugin,
            version: "1".into(),
        })
    }

    async fn call_tool(
        &self,
        _tool: &str,
        _args: Map<String, Value>,
    ) -> Result<String, PluginError> {
        Ok("x".repeat(5000))
    }
}

#[tokio::test]
async fn a_full_queue_with_a_stalled_host_ends_serve_with_a_protocol_error() {
    // The plugin's output pipe is 16 bytes and nobody reads it: the writer stalls.
    let (mut host_w, plugin_r) = duplex(64 * 1024);
    let (plugin_w, _host_r) = duplex(16);
    let init = Request::new(
        1,
        "initialize",
        json!({"protocol":1,"plugin":"t","config":{},"secrets":{},"data_dir":"/","time_zone":"UTC","now":"2026-12-19T10:00:00Z"}),
    );
    let call = Request::new(2, METHOD_TOOL_CALL, json!({"tool":"t","args":{}}));
    for r in [init, call] {
        let mut line = serde_json::to_string(&r).unwrap_or_default();
        line.push('\n');
        host_w.write_all(line.as_bytes()).await.unwrap_or_default();
    }
    let started = Instant::now();
    let result = serve_with(Big, plugin_r, plugin_w, 1000, Duration::from_millis(100)).await;
    assert!(matches!(result, Err(ServeError::Protocol(m)) if m.contains("queue full")));
    assert!(started.elapsed() < Duration::from_secs(3));
}
