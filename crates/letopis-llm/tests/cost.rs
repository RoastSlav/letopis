//! The router prices every call it records: the cost and its
//! source travel with the `model_calls` row, against a fake provider that reports
//! tokens and a `kv` store holding the LiteLLM table. No network.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use common::RecordingLog;
use jiff::SignedDuration;
use letopis_core::{
    error::{ModelError, StoreError},
    model::{Cost, ModelCall, ModelRequest, ModelResponse, Role, Usage},
    ports::{KvStore, ModelCallLog, Models},
    pricing::{CostSource, ModelPrices},
};
use letopis_llm::{
    LITELLM_KV_KEY, Pricing, Provider, ProviderError, ReasoningBudget, Router, ring_provider,
};
use letopis_testkit::{FakeClock, MemoryStore};

/// A provider that answers from a script: each call takes the next result, the last
/// one repeats.
struct Scripted {
    name: String,
    local: bool,
    /// The configured model id, for the price lookup's fallback.
    configured: String,
    results: Mutex<Vec<Result<ModelResponse, ProviderError>>>,
}

impl Scripted {
    fn new(name: &str, local: bool, results: Vec<Result<ModelResponse, ProviderError>>) -> Self {
        Self {
            name: name.into(),
            local,
            configured: String::new(),
            results: Mutex::new(results),
        }
    }

    /// Sets the configured model id the provider reports for the price lookup.
    fn with_configured_model(mut self, model: &str) -> Self {
        self.configured = model.into();
        self
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.configured
    }

    fn is_local(&self) -> bool {
        self.local
    }
    fn trusted(&self) -> bool {
        false // cost is independent of trust: these providers are never trusted
    }

    fn supports_images(&self) -> bool {
        true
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

/// One answered turn: the model id, the tokens and the cost the provider reported.
fn answer(model: &str, input_tokens: u32, output_tokens: u32, cost: Cost) -> ModelResponse {
    ModelResponse {
        text: "hi".into(),
        provider: "p".into(),
        model: model.into(),
        usage: Usage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            cost,
        },
    }
}

/// A router over the `chat` chain with the given providers and pricing.
fn build<L: ModelCallLog + 'static>(
    providers: Vec<Arc<dyn Provider>>,
    log: Arc<L>,
    pricing: Pricing,
) -> Router {
    build_with_clock(providers, log, pricing, Arc::new(FakeClock::new()))
}

/// A router over the `chat` chain with a clock the test can advance.
fn build_with_clock<L: ModelCallLog + 'static>(
    providers: Vec<Arc<dyn Provider>>,
    log: Arc<L>,
    pricing: Pricing,
    clock: Arc<FakeClock>,
) -> Router {
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, vec![providers[0].name().to_string()]);
    Router::new(providers, chains, HashMap::new(), log, clock)
        .unwrap()
        .with_pricing(pricing)
}

/// The `kv` store with a LiteLLM table stored under `pricing:litellm`, in the shape
/// the daily refresh writes (the router reads it back through serde).
async fn kv_with(model: &str, input_per_mtok: f64, output_per_mtok: f64) -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::new());
    let stored = serde_json::json!({
        "fetched_at": "2026-12-09T04:00:00Z",
        "models": {
            model: { "input_per_mtok": input_per_mtok, "output_per_mtok": output_per_mtok }
        }
    });
    store.kv_set(LITELLM_KV_KEY, &stored).await.unwrap();
    store
}

/// The router writes the LiteLLM price and its source on the call — a fake
/// provider reporting tokens, the table in `kv`.
#[tokio::test]
async fn the_litellm_price_and_its_source_are_recorded() {
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("gpt-test", 1000, 500, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("gpt-test", 2.5, 10.0).await),
        },
    );

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    // 1000 × 2.5 + 500 × 10 = 7500 micro-USD, and the answer carries the price too.
    assert_eq!(response.usage.cost, Cost::MicroUsd(7500));

    let calls = log.calls.lock().unwrap();
    assert_eq!(
        calls[0].usage.as_ref().map(|usage| usage.cost),
        Some(Cost::MicroUsd(7500))
    );
    assert_eq!(calls[0].cost_source, Some(CostSource::Litellm));
}

/// A provider-reported cost beats the tables: it is recorded as reported.
#[tokio::test]
async fn a_reported_cost_wins() {
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("gpt-test", 1000, 500, Cost::MicroUsd(123)))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("gpt-test", 2.5, 10.0).await),
        },
    );

    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    let calls = log.calls.lock().unwrap();
    assert_eq!(
        calls[0].usage.as_ref().map(|usage| usage.cost),
        Some(Cost::MicroUsd(123))
    );
    assert_eq!(calls[0].cost_source, Some(CostSource::ProviderReported));
}

/// A manual price covers a model the LiteLLM table does not have.
#[tokio::test]
async fn a_manual_price_is_recorded() {
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("secret-model", 100, 100, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let mut manual = BTreeMap::new();
    manual.insert(
        "cloud/secret-model".to_string(),
        ModelPrices {
            input_per_mtok: 1.0,
            output_per_mtok: 2.0,
        },
    );
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual,
            kv: Some(kv_with("gpt-test", 2.5, 10.0).await),
        },
    );

    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    let calls = log.calls.lock().unwrap();
    // 100 × 1.0 + 100 × 2.0 = 300 micro-USD.
    assert_eq!(
        calls[0].usage.as_ref().map(|usage| usage.cost),
        Some(Cost::MicroUsd(300))
    );
    assert_eq!(calls[0].cost_source, Some(CostSource::Manual));
}

/// A local provider with nothing else is zero with source `local`.
#[tokio::test]
async fn a_local_provider_is_free_and_local() {
    let provider = Arc::new(Scripted::new(
        "local",
        true,
        vec![Ok(answer("qwen-test", 10, 5, Cost::Free))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(vec![provider], log.clone(), Pricing::default());

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::Free);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls[0].cost_source, Some(CostSource::Local));
}

/// Trust does not touch cost: an untrusted local provider is still free and `local`.
#[tokio::test]
async fn an_untrusted_local_provider_is_still_free() {
    let provider = Arc::new(Scripted::new(
        "local",
        true,
        vec![Ok(answer("qwen-test", 10, 5, Cost::Free))],
    ));
    assert!(!provider.trusted());
    let log = Arc::new(RecordingLog::default());
    let router = build(vec![provider], log.clone(), Pricing::default());
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::Free);
    assert_eq!(
        log.calls.lock().unwrap()[0].cost_source,
        Some(CostSource::Local)
    );
}

/// Nothing prices the call: unknown and unpriced, never silently free.
#[tokio::test]
async fn an_unpriced_call_is_not_silently_free() {
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("mystery", 10, 5, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(vec![provider], log.clone(), Pricing::default());

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::Unknown);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls[0].cost_source, Some(CostSource::Unpriced));
}

/// A cost above the database's BIGINT clamps to its top and the call
/// is still recorded — it never vanishes from the log.
#[tokio::test]
async fn a_huge_cost_is_clamped_and_recorded() {
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("m", 10_000, 0, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let mut manual = BTreeMap::new();
    // A runaway manual price: 1e15 per Mtok × 10,000 tokens is 1e19 micro-USD.
    manual.insert(
        "cloud/m".to_string(),
        ModelPrices {
            input_per_mtok: 1e15,
            output_per_mtok: 0.0,
        },
    );
    let router = build(vec![provider], log.clone(), Pricing { manual, kv: None });

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .expect("the call succeeds even when its cost is enormous");
    assert_eq!(response.usage.cost, Cost::MicroUsd(i64::MAX as u64));
    let calls = log.calls.lock().unwrap();
    assert_eq!(
        calls[0].usage.as_ref().map(|usage| usage.cost),
        Some(Cost::MicroUsd(i64::MAX as u64))
    );
    assert_eq!(calls[0].cost_source, Some(CostSource::Manual));
}

/// A reported `usage.cost` is never discarded, even for a local
/// provider — the call keeps the price the provider reported.
#[tokio::test]
async fn a_local_provider_keeps_a_reported_cost() {
    ring_provider();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model": "qwen-test",
                "choices": [{ "message": { "content": "hi" } }],
                "usage": { "prompt_tokens": 5, "completion_tokens": 2, "cost": 0.0012 },
            })),
        )
        .mount(&server)
        .await;

    let settings = letopis_llm::OpenAiSettings {
        name: "qwen".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: None,
        model: "qwen-test".into(),
        local: true,
        trusted: true,
        reasoning: letopis_llm::ReasoningStyle::Qwen,
        vision: false,
        timeout_secs: 30,
    };
    let provider = letopis_llm::OpenAiProvider::new(settings).unwrap();
    let result = provider
        .complete(&ModelRequest::new(Role::Chat, "sys", "hi"), None)
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let response = result.unwrap();
    assert_eq!(response.usage.cost, Cost::MicroUsd(1200));
}

/// One call through a router over a wiremock OpenAI provider that answers with the
/// given `usage`; returns the response and the recorded row.
async fn reported_cost_call(
    usage: serde_json::Value,
    kv: Option<Arc<dyn KvStore>>,
) -> (ModelResponse, ModelCall) {
    ring_provider();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model": "qwen-test",
                "choices": [{ "message": { "content": "hi" } }],
                "usage": usage,
            })),
        )
        .mount(&server)
        .await;

    let settings = letopis_llm::OpenAiSettings {
        name: "qwen".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: None,
        model: "qwen-test".into(),
        local: false,
        trusted: false,
        reasoning: letopis_llm::ReasoningStyle::Qwen,
        vision: false,
        timeout_secs: 30,
    };
    let provider = Arc::new(letopis_llm::OpenAiProvider::new(settings).unwrap());
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv,
        },
    );
    let result = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let response = result.unwrap();
    let calls = log.calls.lock().unwrap();
    (response, calls[0].clone())
}

/// A negative reported cost is not a price — the call falls through
/// to the table and is priced there, never silently free at zero.
#[tokio::test]
async fn a_negative_reported_cost_falls_through_to_the_table() {
    let (response, call) = reported_cost_call(
        serde_json::json!({ "prompt_tokens": 5, "completion_tokens": 2, "cost": -5.0 }),
        Some(kv_with("qwen-test", 2.5, 10.0).await),
    )
    .await;
    // ceil(5 × 2.5 + 2 × 10) = 33 micro-USD from the table.
    assert_eq!(response.usage.cost, Cost::MicroUsd(33));
    assert_eq!(call.cost_source, Some(CostSource::Litellm));
}

/// A runaway reported cost clamps to the BIGINT top — the store can
/// write the row, so the call stays in the log instead of vanishing.
#[tokio::test]
async fn a_runaway_reported_cost_clamps_to_the_bigint_top() {
    let (response, call) = reported_cost_call(
        serde_json::json!({ "prompt_tokens": 5, "completion_tokens": 2, "cost": 1e300 }),
        None,
    )
    .await;
    assert_eq!(response.usage.cost, Cost::MicroUsd(i64::MAX as u64));
    assert_eq!(call.cost_source, Some(CostSource::ProviderReported));
}

/// A cost that is not a number (the wire's "NaN") is unknown — with
/// no table behind it the call is unpriced, never silently free.
#[tokio::test]
async fn a_non_numeric_reported_cost_leaves_the_call_unpriced() {
    let (response, call) = reported_cost_call(
        serde_json::json!({ "prompt_tokens": 5, "completion_tokens": 2, "cost": "NaN" }),
        None,
    )
    .await;
    assert_eq!(response.usage.cost, Cost::Unknown);
    assert_eq!(call.cost_source, Some(CostSource::Unpriced));
}

/// The configured provider name prefixes the candidates — a
/// provider named `openrouter` matches the table's `openrouter/…` entry.
#[tokio::test]
async fn the_provider_name_prefix_matches_the_table() {
    let provider = Arc::new(Scripted::new(
        "openrouter",
        false,
        vec![Ok(answer(
            "anthropic/claude-test",
            1000,
            500,
            Cost::Unknown,
        ))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("openrouter/anthropic/claude-test", 2.0, 4.0).await),
        },
    );
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    // 1000 × 2.0 + 500 × 4.0 = 4000 micro-USD from the prefixed entry.
    assert_eq!(response.usage.cost, Cost::MicroUsd(4000));
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls[0].cost_source, Some(CostSource::Litellm));
}

/// A Groq-hosted model does not match an `openai/` entry — the
/// generic compatibility kind is not a table namespace.
#[tokio::test]
async fn a_groq_hosted_model_cannot_match_an_openai_entry() {
    let provider = Arc::new(Scripted::new(
        "groq",
        false,
        vec![Ok(answer("gpt-test", 1000, 500, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("openai/gpt-test", 2.0, 4.0).await),
        },
    );
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::Unknown);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls[0].cost_source, Some(CostSource::Unpriced));
}

/// A local provider is zero even when its model name is in the
/// LiteLLM table.
#[tokio::test]
async fn a_local_provider_is_free_even_with_a_table_entry() {
    let provider = Arc::new(Scripted::new(
        "local",
        true,
        vec![Ok(answer("qwen-test", 10, 5, Cost::Free))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("qwen-test", 2.5, 10.0).await),
        },
    );

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::Free);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls[0].cost_source, Some(CostSource::Local));
}

/// A dated model id the response returned falls back to the
/// configured id — the table only has the configured name.
#[tokio::test]
async fn a_dated_returned_id_falls_back_to_the_configured_id() {
    let provider = Arc::new(
        Scripted::new(
            "cloud",
            false,
            vec![Ok(answer("gpt-4o-2024-11-20", 1000, 500, Cost::Unknown))],
        )
        .with_configured_model("gpt-4o"),
    );
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv_with("gpt-4o", 2.5, 10.0).await),
        },
    );

    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    let calls = log.calls.lock().unwrap();
    // 1000 × 2.5 + 500 × 10 = 7500, priced under the configured id.
    assert_eq!(
        calls[0].usage.as_ref().map(|usage| usage.cost),
        Some(Cost::MicroUsd(7500))
    );
    assert_eq!(calls[0].cost_source, Some(CostSource::Litellm));
}

/// A call log whose state counts attempts and can be told to fail the first writes.
#[derive(Default)]
struct RetryLog {
    state: Mutex<RetryState>,
}

#[derive(Default)]
struct RetryState {
    calls: Vec<ModelCall>,
    attempts: usize,
    fails_left: usize,
}

#[async_trait]
impl ModelCallLog for RetryLog {
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError> {
        let mut state = self.state.lock().unwrap();
        state.attempts += 1;
        if state.fails_left > 0 {
            state.fails_left -= 1;
            return Err(StoreError::NotFound("the retry test".to_string()));
        }
        state.calls.push(call.clone());
        Ok(())
    }
}

/// A failing log is retried once — the call lands after one failure.
#[tokio::test]
async fn a_failing_log_is_retried_once() {
    let provider = Arc::new(Scripted::new(
        "local",
        true,
        vec![Ok(answer("m", 10, 5, Cost::Free))],
    ));
    let log = Arc::new(RetryLog::default());
    log.state.lock().unwrap().fails_left = 1;
    let router = build(vec![provider], log.clone(), Pricing::default());

    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .expect("a logging failure is never a failed call");
    let state = log.state.lock().unwrap();
    assert_eq!(state.attempts, 2, "the first failure is retried once");
    assert_eq!(state.calls.len(), 1, "the call is recorded after the retry");
}

/// A failed attempt that reached the provider
/// (a timeout) is recorded with a source — unpriced for cloud — while a 4xx refusal
/// and an attempt skipped before sending stay without one.
#[tokio::test]
async fn reached_failures_get_a_source_refusals_and_skips_do_not() {
    let cloud = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Err(ProviderError::Timeout)],
    ));
    let local = Arc::new(Scripted::new(
        "local",
        true,
        // A refusal does not back the provider off, so the second call tries it
        // again (a backed-off provider would be skipped, not failed).
        vec![Err(ProviderError::Refused("bad key".into()))],
    ));
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, vec!["cloud".to_string(), "local".to_string()]);
    let router = Router::new(
        vec![cloud, local],
        chains,
        HashMap::new(),
        log.clone(),
        Arc::new(FakeClock::new()),
    )
    .unwrap()
    .with_pricing(Pricing::default());

    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    // A second call: cloud is backed off, so it is skipped before sending.
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].provider, "cloud");
    assert_eq!(
        calls[0].cost_source,
        Some(CostSource::Unpriced),
        "a timeout reached the provider: the call may have used tokens"
    );
    assert_eq!(calls[1].provider, "local");
    assert_eq!(calls[1].cost_source, None, "a 4xx never reached the model");
    assert_eq!(calls[2].provider, "cloud");
    assert_eq!(
        calls[2].cost_source, None,
        "a skip before sending stays source-less"
    );
    assert_eq!(calls[3].provider, "local");
    assert_eq!(
        calls[3].cost_source, None,
        "a 4xx never reached the model, on the retry either"
    );
}

/// Only the errors that mean the request reached the provider — a
/// timeout, a bad response, a 5xx — get a cost source; connection failures, 429 and
/// other 4xx stay source-less, local or cloud.
#[tokio::test]
async fn only_errors_that_reached_the_provider_get_a_source() {
    let providers: Vec<Arc<dyn Provider>> = vec![
        Arc::new(Scripted::new(
            "timeout",
            false,
            vec![Err(ProviderError::Timeout)],
        )),
        Arc::new(Scripted::new(
            "bad-body",
            false,
            vec![Err(ProviderError::BadResponse("nope".into()))],
        )),
        Arc::new(Scripted::new(
            "server-500",
            false,
            vec![Err(ProviderError::Unreachable("HTTP 500: boom".into()))],
        )),
        Arc::new(Scripted::new(
            "server-503",
            false,
            vec![Err(ProviderError::Unreachable("HTTP 503: later".into()))],
        )),
        Arc::new(Scripted::new(
            "dns",
            false,
            vec![Err(ProviderError::Unreachable("dns failure".into()))],
        )),
        Arc::new(Scripted::new(
            "quota",
            false,
            vec![Err(ProviderError::OutOfQuota {
                retry_after_secs: None,
            })],
        )),
        Arc::new(Scripted::new(
            "refused",
            false,
            vec![Err(ProviderError::Refused("HTTP 400: bad".into()))],
        )),
        Arc::new(Scripted::new(
            "local-timeout",
            true,
            vec![Err(ProviderError::Timeout)],
        )),
    ];
    let names: Vec<String> = providers
        .iter()
        .map(|provider| provider.name().to_string())
        .collect();
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, names);
    let router = Router::new(
        providers,
        chains,
        HashMap::new(),
        log.clone(),
        Arc::new(FakeClock::new()),
    )
    .unwrap()
    .with_pricing(Pricing::default());

    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    let expected = [
        Some(CostSource::Unpriced), // timeout: reached the provider
        Some(CostSource::Unpriced), // bad response: an answer came back
        Some(CostSource::Unpriced), // 5xx: the server answered
        Some(CostSource::Unpriced), // 5xx: the server answered
        None,                       // connection failure: never got there
        None,                       // 429: refused before the model
        None,                       // 4xx: refused before the model
        Some(CostSource::Local),    // a local provider that timed out
    ];
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), expected.len());
    for (call, source) in calls.iter().zip(&expected) {
        assert_eq!(
            call.cost_source, *source,
            "provider {} got the wrong source",
            call.provider
        );
    }
}

/// A 5xx from the real HTTP provider is recorded unpriced — the
/// request reached the server and may have used tokens.
#[tokio::test]
async fn a_server_error_is_recorded_unpriced() {
    ring_provider();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/chat/completions"))
        .respond_with(wiremock::ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let settings = letopis_llm::OpenAiSettings {
        name: "qwen".into(),
        base_url: format!("{}/v1", server.uri()),
        api_key: None,
        model: "qwen-test".into(),
        local: false,
        trusted: false,
        reasoning: letopis_llm::ReasoningStyle::Qwen,
        vision: false,
        timeout_secs: 30,
    };
    let provider = Arc::new(letopis_llm::OpenAiProvider::new(settings).unwrap());
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, vec!["qwen".to_string()]);
    let router = Router::new(
        vec![provider],
        chains,
        HashMap::new(),
        log.clone(),
        Arc::new(FakeClock::new()),
    )
    .unwrap()
    .with_pricing(Pricing::default());

    let result = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let error = result.unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].cost_source,
        Some(CostSource::Unpriced),
        "a 5xx reached the server"
    );
}

/// A `kv` store that counts reads of the price table.
struct CountingKv {
    inner: Arc<MemoryStore>,
    reads: AtomicUsize,
}

#[async_trait]
impl KvStore for CountingKv {
    async fn kv_get(&self, key: &str) -> Result<Option<serde_json::Value>, StoreError> {
        if key == LITELLM_KV_KEY {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.kv_get(key).await
    }

    /// Loops [`kv_get`](Self::kv_get) so a price-table read still counts here.
    async fn kv_get_many(
        &self,
        keys: &[String],
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError> {
        let mut out = Vec::new();
        for key in keys {
            if let Some(value) = self.kv_get(key).await? {
                out.push((key.clone(), value));
            }
        }
        Ok(out)
    }

    async fn kv_set(&self, key: &str, value: &serde_json::Value) -> Result<(), StoreError> {
        self.inner.kv_set(key, value).await
    }

    async fn kv_delete(&self, key: &str) -> Result<(), StoreError> {
        self.inner.kv_delete(key).await
    }

    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.kv_keys(prefix).await
    }
}

/// The router caches the parsed table — `kv` is read at most once
/// per five minutes, not once per call — and a refreshed fetch time replaces it.
#[tokio::test]
async fn the_table_is_read_at_most_every_five_minutes() {
    let store = Arc::new(MemoryStore::new());
    let stored = serde_json::json!({
        "fetched_at": "2026-12-09T04:00:00Z",
        "models": { "gpt-test": { "input_per_mtok": 2.5, "output_per_mtok": 10.0 } }
    });
    store.kv_set(LITELLM_KV_KEY, &stored).await.unwrap();
    let kv = Arc::new(CountingKv {
        inner: store,
        reads: AtomicUsize::new(0),
    });
    let clock = Arc::new(FakeClock::new());
    let provider = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Ok(answer("gpt-test", 1000, 500, Cost::Unknown))],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build_with_clock(
        vec![provider],
        log.clone(),
        Pricing {
            manual: BTreeMap::new(),
            kv: Some(kv.clone()),
        },
        clock.clone(),
    );

    // First call: the table is read and cached.
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "one"))
        .await
        .unwrap();
    assert_eq!(response.usage.cost, Cost::MicroUsd(7500));
    assert_eq!(kv.reads.load(Ordering::SeqCst), 1);

    // Second call: the cache is fresh, `kv` is not read again.
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "two"))
        .await
        .unwrap();
    assert_eq!(kv.reads.load(Ordering::SeqCst), 1);

    // Past the five-minute window: read again.
    clock.advance(SignedDuration::from_secs(301));
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "three"))
        .await
        .unwrap();
    assert_eq!(kv.reads.load(Ordering::SeqCst), 2);
}
