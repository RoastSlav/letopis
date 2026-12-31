//! The rerank path: the OpenAI-compatible provider's `/rerank` call
//! against a mock server, and the router's skipping of providers that cannot rerank.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::RecordingLog;
use letopis_core::item::Sensitivity;
use letopis_core::model::{Cost, ModelRequest, ModelResponse, RerankInput, Role, Usage};
use letopis_core::ports::Models;
use letopis_llm::openai::{OpenAiProvider, OpenAiSettings, ReasoningStyle};
use letopis_llm::{Provider, ProviderError, ReasoningBudget, Router, ring_provider};
use letopis_testkit::FakeClock;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn settings(base_url: String) -> OpenAiSettings {
    OpenAiSettings {
        name: "reranker".into(),
        base_url,
        api_key: None,
        model: "hs-rerank-1".into(),
        local: true,
        trusted: true,
        reasoning: ReasoningStyle::None,
        vision: false,
        timeout_secs: 30,
    }
}

fn provider(base_url: String) -> OpenAiProvider {
    OpenAiProvider::new(settings(base_url)).unwrap()
}

/// A rerank request: the payload travels in `user` as JSON (a rerank call is not a
/// chat turn).
fn rerank_request(sensitivity: Sensitivity) -> ModelRequest {
    let input = RerankInput {
        query: "the LG NeatStack".into(),
        documents: vec!["First note".into(), "Second note".into()],
    };
    ModelRequest {
        role: Role::Rerank,
        system: String::new(),
        user: serde_json::to_string(&input).unwrap(),
        images: Vec::new(),
        json: false,
        reasoning: false,
        sensitivity,
    }
}

/// 1. The Cohere/Jina/vLLM shape: `results[]` with `relevance_score`, normalised to
/// the engine's `[{"index": i, "score": s}]`, and the request body carries model,
/// query and documents.
#[tokio::test]
async fn openai_rerank_normalises_the_scores() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/rerank"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "hs-rerank-1",
            "results": [
                { "index": 0, "relevance_score": 0.2 },
                { "index": 1, "relevance_score": 0.9 }
            ],
            "usage": { "prompt_tokens": 11 }
        })))
        .mount(&server)
        .await;

    let result = provider(format!("{}/v1", server.uri()))
        .complete(&rerank_request(Sensitivity::Normal), None)
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let response = result.unwrap();

    let scores: Vec<Value> = serde_json::from_str(&response.text).unwrap();
    assert_eq!(scores.len(), 2);
    assert_eq!(scores[0]["index"], 0);
    assert!((scores[0]["score"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    assert!((scores[1]["score"].as_f64().unwrap() - 0.9).abs() < 1e-6);

    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["model"], "hs-rerank-1");
    assert_eq!(body["query"], "the LG NeatStack");
    assert_eq!(body["documents"].as_array().unwrap().len(), 2);
}

/// 2. The TEI shape: a bare array with `score` works the same.
#[tokio::test]
async fn openai_rerank_accepts_the_tei_shape() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/rerank"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "index": 0, "score": 0.1 },
            { "index": 1, "score": 0.8 }
        ])))
        .mount(&server)
        .await;

    let result = provider(format!("{}/v1", server.uri()))
        .complete(&rerank_request(Sensitivity::Normal), None)
        .await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let response = result.unwrap();
    let scores: Vec<Value> = serde_json::from_str(&response.text).unwrap();
    assert_eq!(scores.len(), 2);
    assert!((scores[1]["score"].as_f64().unwrap() - 0.8).abs() < 1e-6);
}

/// 3. A response without any usable score is a bad response, not an empty ranking.
#[tokio::test]
async fn openai_rerank_without_scores_fails() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/rerank"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": [] })))
        .mount(&server)
        .await;

    let result = provider(format!("{}/v1", server.uri()))
        .complete(&rerank_request(Sensitivity::Normal), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(
        matches!(error, ProviderError::BadResponse(_)),
        "got {error:?}"
    );
}

/// A provider that answers from a script and says whether it can rerank.
struct Scripted {
    name: String,
    local: bool,
    rerank: bool,
    results: Mutex<Vec<Result<ModelResponse, ProviderError>>>,
}

impl Scripted {
    fn new(
        name: &str,
        local: bool,
        rerank: bool,
        results: Vec<Result<ModelResponse, ProviderError>>,
    ) -> Self {
        Self {
            name: name.into(),
            local,
            rerank,
            results: Mutex::new(results),
        }
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_local(&self) -> bool {
        self.local
    }
    fn trusted(&self) -> bool {
        self.is_local()
    }

    fn supports_images(&self) -> bool {
        false
    }

    fn supports_rerank(&self) -> bool {
        self.rerank
    }

    async fn complete(
        &self,
        _req: &ModelRequest,
        _budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        let mut results = self.results.lock().unwrap();
        if results.is_empty() {
            return Err(ProviderError::Unreachable("script exhausted".into()));
        }
        if results.len() > 1 {
            results.remove(0)
        } else {
            results[0].clone()
        }
    }
}

fn answer(name: &str) -> Result<ModelResponse, ProviderError> {
    Ok(ModelResponse {
        text: format!("scores from {name}"),
        provider: name.into(),
        model: format!("{name}-model"),
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cost: Cost::Free,
        },
    })
}

fn build_router(
    providers: Vec<Arc<dyn Provider>>,
    chain: Vec<String>,
    log: Arc<RecordingLog>,
) -> Router {
    let mut chains: HashMap<Role, Vec<String>> = HashMap::new();
    chains.insert(Role::Rerank, chain);
    Router::new(
        providers,
        chains,
        HashMap::new(),
        log,
        Arc::new(FakeClock::new()),
    )
    .unwrap()
}

/// 4. A provider that cannot rerank (the Codex CLI cannot) is skipped for a rerank
/// request; the next one in the chain answers, and the skip is recorded.
#[tokio::test]
async fn router_skips_providers_that_cannot_rerank() {
    let plain = Arc::new(Scripted::new("plain", true, false, vec![]));
    let reranker = Arc::new(Scripted::new(
        "reranker",
        true,
        true,
        vec![answer("reranker")],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build_router(
        vec![plain, reranker],
        vec!["plain".into(), "reranker".into()],
        log.clone(),
    );

    let response = router
        .complete(rerank_request(Sensitivity::Normal))
        .await
        .unwrap();
    assert_eq!(response.text, "scores from reranker");

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok, "the plain provider was skipped");
    assert!(
        calls[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("no rerank support")
    );
    assert!(calls[1].ok);
}

/// 5. A `Sensitive` rerank request never reaches a cloud provider: the router
/// skips it like every other sensitive pin, and the local provider answers.
#[tokio::test]
async fn router_keeps_sensitive_off_cloud_rerank() {
    let cloud = Arc::new(Scripted::new("cloud", false, true, vec![]));
    let local = Arc::new(Scripted::new("local", true, true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let router = build_router(
        vec![cloud, local],
        vec!["cloud".into(), "local".into()],
        log.clone(),
    );

    let response = router
        .complete(rerank_request(Sensitivity::Sensitive))
        .await
        .unwrap();
    assert_eq!(response.text, "scores from local");
    let calls = log.calls.lock().unwrap();
    assert!(
        calls[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("sensitive")
    );
}
