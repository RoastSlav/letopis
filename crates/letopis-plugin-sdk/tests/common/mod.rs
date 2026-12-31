//! Shared test helpers: a recording host handler.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(dead_code)]

use std::sync::Mutex;

use async_trait::async_trait;
use letopis_plugin_sdk::HostHandler;
use letopis_plugin_sdk::protocol::{
    CaptureAddParams, CaptureAddResult, LogParams, NotifyParams, RpcError,
};

/// Records everything the plugin sends to the host.
#[derive(Default)]
pub struct Recorder {
    pub captures: Mutex<Vec<CaptureAddParams>>,
    pub notices: Mutex<Vec<String>>,
    pub logs: Mutex<Vec<LogParams>>,
}

#[async_trait]
impl HostHandler for Recorder {
    async fn capture_add(&self, params: CaptureAddParams) -> Result<CaptureAddResult, RpcError> {
        let mut c = self.captures.lock().unwrap();
        c.push(params);
        Ok(CaptureAddResult {
            capture: format!("cap-{}", c.len()),
            duplicate: false,
        })
    }

    async fn notify(&self, params: NotifyParams) -> Result<(), RpcError> {
        self.notices.lock().unwrap().push(params.text);
        Ok(())
    }

    async fn log(&self, params: LogParams) {
        self.logs.lock().unwrap().push(params);
    }
}

pub fn init_params() -> letopis_plugin_sdk::protocol::InitializeParams {
    serde_json::from_value(serde_json::json!({
        "protocol": 1,
        "plugin": "test",
        "config": {"mode": "fast"},
        "secrets": {"echo_token": "s3"},
        "data_dir": "/tmp/test-data",
        "time_zone": "Europe/Sofia",
        "now": "2026-12-19T10:00:00Z"
    }))
    .unwrap()
}
