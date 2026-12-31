//! The router's second-chance logging: when recording a model
//! call fails twice, the second failure is logged at error level — an unrecorded call
//! must not pass silently.
//!
//! This is the only test in this binary on purpose: capturing `tracing` events is not
//! safe to run alongside other tests that emit tracing events in the same process
//! (the same reason as `letopis-config/tests/dreaming_warning.rs`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_core::{
    error::StoreError,
    model::{Cost, ModelCall, ModelRequest, ModelResponse, Role, Usage},
    ports::{ModelCallLog, Models},
};
use letopis_llm::{Provider, ProviderError, ReasoningBudget, Router};
use letopis_testkit::FakeClock;

/// A log that is always down.
#[derive(Default)]
struct AlwaysFailLog;

#[async_trait]
impl ModelCallLog for AlwaysFailLog {
    async fn record(&self, _call: &ModelCall) -> Result<(), StoreError> {
        Err(StoreError::NotFound("the log is down".to_string()))
    }
}

/// A local provider that always answers.
struct OkProvider;

#[async_trait]
impl Provider for OkProvider {
    fn name(&self) -> &str {
        "local"
    }

    fn is_local(&self) -> bool {
        true
    }
    fn trusted(&self) -> bool {
        self.is_local()
    }

    fn supports_images(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        _req: &ModelRequest,
        _budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        Ok(ModelResponse {
            text: "hi".into(),
            provider: "local".into(),
            model: "m".into(),
            usage: Usage {
                input_tokens: Some(1),
                output_tokens: Some(1),
                cost: Cost::Free,
            },
        })
    }
}

/// A buffer that collects what a logging subscriber writes to it.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // A poisoned lock still holds the bytes written before the panic.
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The call still succeeds when the log is down, and after two failures the router
/// logs at error level (with one warning for the retry).
#[test]
fn a_call_that_cannot_be_recorded_logs_an_error_after_the_retry() {
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut chains = HashMap::new();
            chains.insert(Role::Chat, vec!["local".to_string()]);
            let router = Router::new(
                vec![Arc::new(OkProvider)],
                chains,
                HashMap::new(),
                Arc::new(AlwaysFailLog),
                Arc::new(FakeClock::new()),
            )
            .unwrap();
            let response = router
                .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
                .await
                .expect("a logging failure is never a failed call");
            assert_eq!(response.text, "hi");
        });
    });
    let logs = String::from_utf8_lossy(&buffer.0.lock().unwrap_or_else(|e| e.into_inner()))
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(
        logs.iter()
            .any(|line| line.contains("WARN") && line.contains("retrying once")),
        "the first failure warns and retries: {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|line| line.contains("ERROR") && line.contains("after two attempts")),
        "the second failure is an error: {logs:?}"
    );
}
