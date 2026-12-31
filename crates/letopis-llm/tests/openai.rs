//! The OpenAI-compatible provider against a mock server (wiremock, no real servers).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::RecordingLog;
use letopis_core::error::ModelError;
use letopis_core::model::{Cost, ModelRequest, Role};
use letopis_core::ports::Models;
use letopis_core::pricing::CostSource;
use letopis_llm::openai::{OpenAiProvider, OpenAiSettings, ReasoningStyle};
use letopis_llm::{Provider, ProviderError, Router, ring_provider};
use letopis_testkit::FakeClock;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn settings(base_url: String) -> OpenAiSettings {
    OpenAiSettings {
        name: "qwen".into(),
        base_url,
        api_key: None,
        model: "qwen4-35b-a3b".into(),
        local: true,
        trusted: true,
        reasoning: ReasoningStyle::Qwen,
        vision: true,
        timeout_secs: 30,
    }
}

fn provider(base_url: String) -> OpenAiProvider {
    OpenAiProvider::new(settings(base_url)).unwrap()
}

fn completion(content: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "model": "qwen4-35b-a3b",
        "choices": [{ "message": { "content": content } }],
        "usage": { "prompt_tokens": 7, "completion_tokens": 3 },
    }))
}

fn sent_body(requests: &[wiremock::Request]) -> Value {
    serde_json::from_slice(&requests[0].body).unwrap()
}

/// 1. A plain text request: both messages, temperature 0.5, no `response_format`,
/// the Qwen switch off, `<think>` blocks removed, usage read, local means free.
#[tokio::test]
async fn text_request() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("<think>x</think> Hello"))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let response = result.unwrap();

    assert_eq!(response.text, "Hello");
    assert_eq!(response.provider, "qwen");
    assert_eq!(response.model, "qwen4-35b-a3b");
    assert_eq!(response.usage.input_tokens, Some(7));
    assert_eq!(response.usage.output_tokens, Some(3));
    assert_eq!(response.usage.cost, Cost::Free);

    let body = sent_body(&requests);
    assert_eq!(
        body["messages"],
        json!([
            { "role": "system", "content": "sys" },
            { "role": "user", "content": "hi" },
        ])
    );
    assert_eq!(body["temperature"], json!(0.5));
    assert!(body.get("response_format").is_none());
    assert_eq!(
        body["chat_template_kwargs"],
        json!({ "enable_thinking": false })
    );
    assert_eq!(body["model"], json!("qwen4-35b-a3b"));
}

/// 4a. 429 with `Retry-After` becomes `OutOfQuota` with the seconds.
#[tokio::test]
async fn rate_limited_maps_to_out_of_quota() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert_eq!(
        error,
        ProviderError::OutOfQuota {
            retry_after_secs: Some(30)
        }
    );
}

/// 4b. 429 without `Retry-After` still says out of quota, with no seconds.
#[tokio::test]
async fn rate_limited_without_retry_after() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert_eq!(
        error,
        ProviderError::OutOfQuota {
            retry_after_secs: None
        }
    );
}

/// 4c. A 401 becomes `Refused` with the body's first characters.
#[tokio::test]
async fn bad_key_maps_to_refused() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("invalid api key"))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert_eq!(
        error,
        ProviderError::Refused("HTTP 401: invalid api key".into())
    );
}

/// 4d. A 500 becomes `Unreachable`.
#[tokio::test]
async fn server_error_maps_to_unreachable() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ProviderError::Unreachable(_)));
}

/// 4e. Empty content (including a think-only reply) becomes `BadResponse`.
#[tokio::test]
async fn empty_content_maps_to_bad_response() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion(""))
        .mount(&server)
        .await;

    let result = provider(server.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ProviderError::BadResponse(_)));

    let think_only = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("<think>only thinking</think>"))
        .mount(&think_only)
        .await;
    let result = provider(think_only.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(think_only);
    let error = result.unwrap_err();
    assert!(matches!(error, ProviderError::BadResponse(_)));

    // An unclosed `<think>` runs to the end and is removed too, so nothing is left.
    let unclosed = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("<think>still thinking"))
        .mount(&unclosed)
        .await;
    let result = provider(unclosed.uri())
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(unclosed);
    let error = result.unwrap_err();
    assert!(matches!(error, ProviderError::BadResponse(_)));
}

/// A reply with `finish_reason: "length"` was cut off at the output
/// limit — a typed error, not a success with partial text. Reasoning counts against
/// the same limit, so the answer may be cut mid-sentence or missing entirely.
#[tokio::test]
async fn finish_reason_length_maps_to_cut_off() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen4-35b-a3b",
            "choices": [{
                "message": { "content": "partial answer" },
                "finish_reason": "length",
            }],
            "usage": { "prompt_tokens": 7, "completion_tokens": 6000 },
        })))
        .mount(&server)
        .await;

    let mut request = ModelRequest::new(Role::Check, "sys", "hi").json();
    request.reasoning = true;
    let budget = letopis_llm::ReasoningBudget {
        max_output_tokens: 6000,
        timeout_secs: 300,
    };
    let result = provider(server.uri())
        .complete(&request, Some(&budget))
        .await;
    // The server is dropped before the result's own unwrap and the match's
    // asserts can panic.
    drop(server);
    let error = result.unwrap_err();
    match error {
        ProviderError::CutOff { model, usage } => {
            assert_eq!(model, "qwen4-35b-a3b");
            assert_eq!(usage.input_tokens, Some(7));
            assert_eq!(usage.output_tokens, Some(6000));
        }
        other => panic!("expected CutOff, got {other:?}"),
    }
}

/// A cut-off reply still spent its tokens — the usage and the reported
/// cost travel with the error, and the router records them on the failed call with
/// the reported cost as its price, so the money reaches the month's budget total.
#[tokio::test]
async fn a_cut_off_reply_records_its_tokens_and_cost() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen4-35b-a3b",
            "choices": [{
                "message": { "content": "partial answer" },
                "finish_reason": "length",
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 6000, "cost": 0.0042 },
        })))
        .mount(&server)
        .await;

    // The router over the mock-backed provider: the cut-off attempt is recorded
    // with its tokens and the reported cost.
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, vec!["qwen".to_string()]);
    let router = Router::new(
        vec![Arc::new(provider(server.uri()))],
        chains,
        HashMap::new(),
        log.clone(),
        Arc::new(FakeClock::new()),
    )
    .unwrap();

    let result = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await;
    // The server is dropped before the result's own unwrap and the asserts can
    // panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert!(!call.ok);
    let usage = call
        .usage
        .as_ref()
        .expect("the cut-off call carries its usage");
    assert_eq!(usage.input_tokens, Some(11));
    assert_eq!(usage.output_tokens, Some(6000));
    // The reported cost is the price of the call, and its source says so.
    assert_eq!(usage.cost, Cost::MicroUsd(4200));
    assert_eq!(call.cost_source, Some(CostSource::ProviderReported));
}

/// 2. JSON with reasoning and a budget: no `response_format` (a grammar would cut the
/// thinking short), the switch on, `max_tokens` from the budget.
#[tokio::test]
async fn json_reasoning_with_budget() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("ok"))
        .mount(&server)
        .await;

    let mut request = ModelRequest::new(Role::Check, "sys", "hi").json();
    request.reasoning = true;
    let budget = letopis_llm::ReasoningBudget {
        max_output_tokens: 6000,
        timeout_secs: 300,
    };
    let result = provider(server.uri())
        .complete(&request, Some(&budget))
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();

    let body = sent_body(&requests);
    assert!(body.get("response_format").is_none());
    assert_eq!(
        body["chat_template_kwargs"],
        json!({ "enable_thinking": true })
    );
    assert_eq!(body["max_tokens"], json!(6000));
    assert_eq!(body["temperature"], json!(0.2));
}

/// A budget without reasoning is ignored: no `max_tokens`, the model keeps its own limit.
#[tokio::test]
async fn budget_without_reasoning_is_ignored() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("ok"))
        .mount(&server)
        .await;

    // `reasoning` is false; the budget travels with the call anyway.
    let request = ModelRequest::new(Role::Chat, "sys", "hi");
    let budget = letopis_llm::ReasoningBudget {
        max_output_tokens: 6000,
        timeout_secs: 300,
    };
    let result = provider(server.uri())
        .complete(&request, Some(&budget))
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();

    let body = sent_body(&requests);
    assert!(body.get("max_tokens").is_none());
}

/// 3. An image request sends an `image_url` part with a `data:<mime>;base64,` URL.
#[tokio::test]
async fn image_request() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(completion("ok"))
        .mount(&server)
        .await;

    let mut request = ModelRequest::new(Role::Vision, "sys", "look");
    request.images = vec![letopis_core::model::ImageInput {
        mime: "image/png".into(),
        bytes: vec![1, 2, 3],
    }];
    let result = provider(server.uri()).complete(&request, None).await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    result.unwrap();

    let body = sent_body(&requests);
    let content = &body["messages"][1]["content"];
    assert!(content.is_array());
    assert_eq!(content[0], json!({ "type": "text", "text": "look" }));
    assert_eq!(content[1]["type"], json!("image_url"));
    assert_eq!(
        content[1]["image_url"]["url"],
        json!("data:image/png;base64,AQID")
    );
}

/// 5. OpenRouter style sends `reasoning.enabled` and reads `usage.cost` into micro-USD.
#[tokio::test]
async fn openrouter_style_and_cost() {
    ring_provider();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "openai/gpt-4o",
            "choices": [{ "message": { "content": "hi" } }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 2, "cost": 0.0012 },
        })))
        .mount(&server)
        .await;

    let mut open_router = settings(server.uri());
    open_router.reasoning = ReasoningStyle::OpenRouter;
    open_router.local = false;
    let result = OpenAiProvider::new(open_router)
        .unwrap()
        .complete(&ModelRequest::new(Role::Chat, "sys", "hey"), None)
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let response = result.unwrap();

    assert_eq!(response.usage.cost, Cost::MicroUsd(1200));
    assert_eq!(response.model, "openai/gpt-4o");

    let body = sent_body(&requests);
    assert_eq!(body["reasoning"], json!({ "enabled": false }));
    assert!(body.get("chat_template_kwargs").is_none());
}
