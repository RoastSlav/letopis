//! The plugin over the SDK's pipe, driven like the hub: `serve` on one end, `Connection`
//! on the other, a temp data dir and the committed test key. A tool call comes back with
//! its coverage footer; bad arguments come back as tool errors the model can retry.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::{TEST_PRIVATE_KEY, ring_provider, test_config};
use jiff::Timestamp;
use letopis_finance::plugin::KEY_SECRET;
use letopis_finance::{FinancePlugin, FixedClock};
use letopis_plugin_sdk::protocol::{
    CaptureAddParams, CaptureAddResult, InitializeParams, LogParams, NotifyParams, RpcError,
};
use letopis_plugin_sdk::{Connection, HostError, HostHandler, serve};
use serde_json::{Map, Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);
const NOW: &str = "2026-12-20T00:00:00Z";

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

/// The host answers nothing and records nothing: the money tools never call the host.
#[derive(Default)]
struct SilentHost;

#[async_trait]
impl HostHandler for SilentHost {
    async fn capture_add(&self, _params: CaptureAddParams) -> Result<CaptureAddResult, RpcError> {
        Ok(CaptureAddResult {
            capture: "cap-1".into(),
            duplicate: false,
        })
    }
    async fn notify(&self, _params: NotifyParams) -> Result<(), RpcError> {
        Ok(())
    }
    async fn log(&self, _params: LogParams) {}
}

/// A plugin served over a pipe on a fresh data dir, initialized with the test key.
async fn connect() -> (tempfile::TempDir, Connection) {
    ring_provider();
    let dir = tempfile::tempdir().expect("dir");
    let (host_end, plugin_end) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_end);
    let clock = Arc::new(FixedClock::new(NOW.parse::<Timestamp>().expect("time")));
    tokio::spawn(async move {
        let _ = serve(FinancePlugin::new(clock), pr, pw).await;
    });
    let (hr, hw) = tokio::io::split(host_end);
    let conn = Connection::new(hr, hw, Arc::new(SilentHost));
    let init = InitializeParams {
        protocol: 1,
        plugin: "finance".into(),
        config: test_config().as_object().cloned().expect("config"),
        secrets: BTreeMap::from([(KEY_SECRET.to_string(), TEST_PRIVATE_KEY.to_string())]),
        data_dir: dir.path().to_string_lossy().into_owned(),
        time_zone: "Europe/Sofia".into(),
        now: NOW.parse::<Timestamp>().expect("time"),
    };
    conn.initialize(init, TIMEOUT).await.expect("initialize");
    (dir, conn)
}

#[tokio::test]
async fn a_tool_call_returns_its_text_with_the_coverage_footer() {
    let (_dir, conn) = connect().await;
    let text = conn
        .call_tool("accounts", args(json!({})), TIMEOUT)
        .await
        .expect("accounts");
    let footer = text.lines().last().expect("a footer");
    assert!(footer.starts_with("accounts: "), "{footer}");
    assert!(footer.contains("data as of never synced"), "{footer}");
}

#[tokio::test]
async fn totals_over_an_empty_store_still_say_what_they_cover() {
    let (_dir, conn) = connect().await;
    let text = conn
        .call_tool("totals", args(json!({})), TIMEOUT)
        .await
        .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("accounts: none"), "{text}");
    assert_eq!(lines.len(), 1, "one footer line and nothing else: {text}");
}

#[tokio::test]
async fn bad_arguments_come_back_as_tool_errors_the_model_can_retry() {
    let (_dir, conn) = connect().await;
    let cases = [
        (
            json!({"from": "2026-12-05", "to": "2026-12-01"}),
            "from` is after `to",
        ),
        (
            json!({"from": "2022-01-01", "to": "2026-01-01"}),
            "over 3 years",
        ),
        (json!({"account": "nope"}), "unknown account"),
    ];
    for (call, why) in cases {
        let err = conn
            .call_tool("totals", args(call), TIMEOUT)
            .await
            .expect_err("a tool error");
        let HostError::Remote { message, .. } = &err else {
            panic!("a remote error, got {err:?}");
        };
        assert!(message.contains(why), "{message} does not say {why}");
    }
}
