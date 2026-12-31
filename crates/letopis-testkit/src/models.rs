//! A scripted [`Models`] fake: answers come from a queue per role, and every request is kept.

use async_trait::async_trait;
use letopis_core::error::ModelError;
use letopis_core::model::{Cost, ModelRequest, ModelResponse, ProviderStatus, Role, Usage};
use letopis_core::ports::Models;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// Answers model calls from per-role queues. A role with an empty queue fails with
/// `ModelError::Unavailable`, like a router whose providers are all down.
#[derive(Debug, Default)]
pub struct ScriptedModels {
    answers: Mutex<HashMap<Role, VecDeque<Result<String, ModelError>>>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedModels {
    /// No answers yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a text answer for a role.
    pub fn answer(&self, role: Role, text: impl Into<String>) -> &Self {
        self.push(role, Ok(text.into()))
    }

    /// Queues a JSON answer for a role.
    pub fn answer_json(&self, role: Role, value: serde_json::Value) -> &Self {
        self.push(role, Ok(value.to_string()))
    }

    /// Queues a failure for a role.
    pub fn fail(&self, role: Role, error: ModelError) -> &Self {
        self.push(role, Err(error))
    }

    fn push(&self, role: Role, answer: Result<String, ModelError>) -> &Self {
        if let Ok(mut a) = self.answers.lock() {
            a.entry(role).or_default().push_back(answer);
        }
        self
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// Requests for one role, in order.
    pub fn requests_for(&self, role: Role) -> Vec<ModelRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.role == role)
            .collect()
    }
}

#[async_trait]
impl Models for ScriptedModels {
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        let role = request.role;
        if let Ok(mut r) = self.requests.lock() {
            r.push(request);
        }
        let next = self
            .answers
            .lock()
            .ok()
            .and_then(|mut a| a.get_mut(&role)?.pop_front());
        match next {
            Some(Ok(text)) => Ok(ModelResponse {
                text,
                provider: "scripted".into(),
                model: "scripted".into(),
                usage: Usage {
                    input_tokens: None,
                    output_tokens: None,
                    cost: Cost::Free,
                },
            }),
            Some(Err(e)) => Err(e),
            None => Err(ModelError::Unavailable {
                tried: vec![format!("scripted: no answer queued for {}", role.as_str())],
                retry_at: None,
                backed_off: true,
            }),
        }
    }

    async fn status(&self) -> Vec<ProviderStatus> {
        vec![ProviderStatus {
            name: "scripted".into(),
            up: true,
            trusted: false,
            detail: None,
        }]
    }
}
