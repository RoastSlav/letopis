//! The `pricing_refresh` job handler: a failed fetch keeps
//! the previous table, a good fetch replaces it with the parsed one, the opt-out does
//! nothing, and an empty parse is a failure. No network: the source is a fake.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_core::error::FetchError;
use letopis_core::job::{Job, JobKind};
use letopis_core::ports::KvStore;
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_hub::{PriceListSource, PriceRefresh};
use letopis_llm::LITELLM_KV_KEY;
use letopis_testkit::{FakeClock, fixtures};

/// A fake price-list source: the body to answer with, or the error to fail with.
/// Counts its calls.
struct FakeSource {
    answer: Mutex<Result<Vec<u8>, FetchError>>,
    calls: Mutex<usize>,
}

impl FakeSource {
    fn ok(body: &str) -> Self {
        Self {
            answer: Mutex::new(Ok(body.as_bytes().to_vec())),
            calls: Mutex::new(0),
        }
    }

    fn failing() -> Self {
        Self {
            answer: Mutex::new(Err(FetchError::Timeout)),
            calls: Mutex::new(0),
        }
    }

    fn call_count(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

#[async_trait]
impl PriceListSource for FakeSource {
    async fn fetch_price_list(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
        *self.calls.lock().unwrap() += 1;
        self.answer.lock().unwrap().clone()
    }
}

/// A LiteLLM-shaped body: two good entries and three malformed ones.
const FIXTURE: &str = r#"{
    "gpt-4o": { "input_cost_per_token": 2.5e-6, "output_cost_per_token": 1e-5 },
    "o3-mini": { "input_cost_per_token": 1.1e-6, "output_cost_per_token": 4.4e-6 },
    "broken-strings": { "input_cost_per_token": "cheap" },
    "broken-negative": { "input_cost_per_token": -1.0, "output_cost_per_token": 1.0 },
    "no-costs": { "max_input_tokens": 1000 }
}"#;

/// The handler under test, with a fake clock at 04:00 on 2026-12-09.
fn refresh(
    store: Arc<letopis_testkit::MemoryStore>,
    source: Arc<dyn PriceListSource>,
    enabled: bool,
) -> PriceRefresh {
    PriceRefresh::new(
        store,
        source,
        "https://example.com/prices.json".to_string(),
        enabled,
        Arc::new(FakeClock::at(fixtures::ts("2026-12-09T04:00:00Z"))),
    )
}

/// An empty job of the right kind (the handler ignores the payload).
fn job() -> Job {
    Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::pricing_refresh(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("pricing_refresh:2026-12-09".to_string()),
    }
}

/// A failed fetch keeps the previous table — the job retries, the `kv` value
/// is untouched.
#[tokio::test]
async fn a_failed_fetch_keeps_the_previous_table() {
    let store = Arc::new(letopis_testkit::MemoryStore::new());
    let old = serde_json::json!({
        "fetched_at": "2026-12-08T04:00:00Z",
        "models": { "old-model": { "input_per_mtok": 1.0, "output_per_mtok": 2.0 } }
    });
    store.kv_set(LITELLM_KV_KEY, &old).await.unwrap();
    let source = Arc::new(FakeSource::failing());

    let result = refresh(store.clone(), source.clone(), true)
        .run(&job())
        .await;
    assert!(
        matches!(result, Err(JobFailure::Retry(_))),
        "got {result:?}"
    );
    assert_eq!(
        store.kv_get(LITELLM_KV_KEY).await.unwrap(),
        Some(old),
        "the previous table is untouched"
    );
}

/// A good fetch replaces the table: the malformed entries are skipped (R13), the fetch
/// time comes from the clock.
#[tokio::test]
async fn a_good_fetch_replaces_the_table() {
    let store = Arc::new(letopis_testkit::MemoryStore::new());
    let source = Arc::new(FakeSource::ok(FIXTURE));

    refresh(store.clone(), source.clone(), true)
        .run(&job())
        .await
        .expect("the refresh succeeds");

    let stored = store
        .kv_get(LITELLM_KV_KEY)
        .await
        .unwrap()
        .expect("a table");
    let models = stored.get("models").expect("the models");
    assert_eq!(models.as_object().map(|m| m.len()), Some(2));
    let gpt = models.get("gpt-4o").expect("the good entry");
    assert!((gpt["input_per_mtok"].as_f64().unwrap() - 2.5).abs() < 1e-9);
    assert!((gpt["output_per_mtok"].as_f64().unwrap() - 10.0).abs() < 1e-9);
    assert_eq!(
        stored.get("fetched_at").and_then(|v| v.as_str()),
        Some("2026-12-09T04:00:00Z")
    );
    assert_eq!(source.call_count(), 1);
}

/// The opt-out (`[pricing] litellm = false`): the job completes without fetching, and
/// the stored table is untouched.
#[tokio::test]
async fn the_opt_out_does_nothing() {
    let store = Arc::new(letopis_testkit::MemoryStore::new());
    store
        .kv_set(LITELLM_KV_KEY, &serde_json::json!({"old": true}))
        .await
        .unwrap();
    let source = Arc::new(FakeSource::failing());

    refresh(store.clone(), source.clone(), false)
        .run(&job())
        .await
        .expect("the opt-out completes");
    assert_eq!(source.call_count(), 0, "the source was never called");
    assert_eq!(
        store.kv_get(LITELLM_KV_KEY).await.unwrap(),
        Some(serde_json::json!({"old": true}))
    );
}

/// A small injected cap stops the parse — the table stores what fit
/// (the refresh warns about the drop; the cap itself is asserted in the core test).
#[tokio::test]
async fn an_injected_cap_truncates_the_table() {
    let store = Arc::new(letopis_testkit::MemoryStore::new());
    let source = Arc::new(FakeSource::ok(
        r#"{
            "a": { "input_cost_per_token": 1e-6 },
            "b": { "input_cost_per_token": 2e-6 },
            "c": { "input_cost_per_token": 3e-6 }
        }"#,
    ));
    let refresh = PriceRefresh::new(
        store.clone(),
        source,
        "https://example.com/prices.json".to_string(),
        true,
        Arc::new(FakeClock::at(fixtures::ts("2026-12-09T04:00:00Z"))),
    )
    .with_max_models(2);

    refresh
        .run(&job())
        .await
        .expect("the capped refresh succeeds");

    let stored = store
        .kv_get(LITELLM_KV_KEY)
        .await
        .unwrap()
        .expect("a table");
    let models = stored
        .get("models")
        .expect("the models")
        .as_object()
        .expect("an object");
    assert_eq!(models.len(), 2, "the cap stopped the parse at two models");
}

/// A missing, malformed or stale (a day or more old) table needs a
/// startup refresh; a fresh one does not.
#[test]
fn a_missing_or_stale_table_needs_a_refresh() {
    use letopis_hub::refresh_needed;

    let now = fixtures::ts("2026-12-09T04:00:00Z");
    // Missing.
    assert!(refresh_needed(None, now));
    // Malformed.
    let malformed = serde_json::json!("not a table");
    assert!(refresh_needed(Some(&malformed), now));
    // Older than a day.
    let old = serde_json::json!({
        "fetched_at": "2026-12-08T03:59:59Z",
        "models": { "m": { "input_per_mtok": 1.0, "output_per_mtok": 1.0 } }
    });
    assert!(refresh_needed(Some(&old), now));
    // Exactly a day old counts as stale.
    let exactly = serde_json::json!({
        "fetched_at": "2026-12-08T04:00:00Z",
        "models": { "m": { "input_per_mtok": 1.0, "output_per_mtok": 1.0 } }
    });
    assert!(refresh_needed(Some(&exactly), now));
    // Fresh.
    let fresh = serde_json::json!({
        "fetched_at": "2026-12-09T03:00:00Z",
        "models": { "m": { "input_per_mtok": 1.0, "output_per_mtok": 1.0 } }
    });
    assert!(!refresh_needed(Some(&fresh), now));
}

/// A body that parses to no models is a failure, not an empty table: the old one
/// stays.
#[tokio::test]
async fn an_empty_parse_keeps_the_previous_table() {
    let store = Arc::new(letopis_testkit::MemoryStore::new());
    let old = serde_json::json!({"fetched_at": "2026-12-08T04:00:00Z", "models": {}});
    store.kv_set(LITELLM_KV_KEY, &old).await.unwrap();
    let source = Arc::new(FakeSource::ok(
        r#"{"broken": {"input_cost_per_token": "x"}}"#,
    ));

    let result = refresh(store.clone(), source, true).run(&job()).await;
    assert!(
        matches!(result, Err(JobFailure::Retry(_))),
        "got {result:?}"
    );
    assert_eq!(store.kv_get(LITELLM_KV_KEY).await.unwrap(), Some(old));
}
