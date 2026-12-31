//! The shared harness for the llm integration tests: a recording model-call log and
//! the scripted answer response the router tests build from.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]
// The harness is compiled into every integration test binary; a given binary may use only
// part of it, and that is not a bug worth a warning per binary.
#![allow(dead_code)]

use std::sync::Mutex;

use async_trait::async_trait;
use letopis_core::{
    error::StoreError,
    model::{Cost, ModelCall, ModelResponse, Usage},
    ports::ModelCallLog,
};
use letopis_llm::ProviderError;

/// Records every attempt for the tests to inspect.
#[derive(Default)]
pub struct RecordingLog {
    /// Every recorded call, in order.
    pub calls: Mutex<Vec<ModelCall>>,
}

#[async_trait]
impl ModelCallLog for RecordingLog {
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError> {
        self.calls.lock().unwrap().push(call.clone());
        Ok(())
    }
}

/// A scripted answer from the provider named `name`.
pub fn answer(name: &str) -> Result<ModelResponse, ProviderError> {
    Ok(ModelResponse {
        text: format!("from {name}"),
        provider: name.into(),
        model: format!("{name}-model"),
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cost: Cost::Subscription,
        },
    })
}
