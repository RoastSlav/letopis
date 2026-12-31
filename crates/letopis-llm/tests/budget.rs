//! The monthly budget at the router: cloud providers are skipped
//! while the gate refuses, the local fallback still answers, the pure case comes
//! back as the typed `BudgetSpent` error, and every recorded call is noted on the
//! gate. Against scripted providers, a fake gate and a fake clock — no network.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::{RecordingLog, answer};
use letopis_core::{
    error::ModelError,
    model::{ModelCall, ModelRequest, ModelResponse, Role},
    ports::{BudgetGate, BudgetRefusal, Models},
    pricing::{CostSource, ModelPrices},
};
use letopis_llm::{Pricing, Provider, ProviderError, ReasoningBudget, Router};
use letopis_testkit::FakeClock;

/// A provider that answers from a script: each call takes the next result, the last
/// one repeats. Records how often it was called.
struct Scripted {
    name: String,
    local: bool,
    /// The configured model id, for the router's pre-call price check.
    /// Empty by default: nothing to look up.
    model: String,
    /// Whether the provider reports a cost per call (OpenRouter-style):
    /// always priced, never skipped as unpriceable.
    reports_cost: bool,
    results: Mutex<Vec<Result<ModelResponse, ProviderError>>>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(name: &str, local: bool, results: Vec<Result<ModelResponse, ProviderError>>) -> Self {
        Self {
            name: name.into(),
            local,
            model: String::new(),
            reports_cost: false,
            results: Mutex::new(results),
            calls: AtomicUsize::new(0),
        }
    }

    /// The configured model id.
    fn with_model(mut self, model: &str) -> Self {
        self.model = model.into();
        self
    }

    /// The provider reports a cost per call.
    fn with_reports_cost(mut self) -> Self {
        self.reports_cost = true;
        self
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn is_local(&self) -> bool {
        self.local
    }
    fn trusted(&self) -> bool {
        self.is_local()
    }

    fn reports_cost(&self) -> bool {
        self.reports_cost
    }

    fn supports_images(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        _req: &ModelRequest,
        _budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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

/// A budget gate with a scripted verdict per role: a role in the map is refused
/// with its refusal, a role that is not there is allowed (the soft mode). Every
/// noted call is kept. `enforcing` marks the hard cap on: the
/// router then also skips an unpriceable cloud provider before the call.
struct FakeGate {
    verdicts: Mutex<HashMap<Role, BudgetRefusal>>,
    noted: Mutex<Vec<ModelCall>>,
    enforcing: bool,
}

impl FakeGate {
    /// A gate that refuses `role` with `refusal` and allows every other role.
    fn new(verdicts: HashMap<Role, BudgetRefusal>) -> Self {
        Self {
            verdicts: Mutex::new(verdicts),
            noted: Mutex::new(Vec::new()),
            enforcing: false,
        }
    }

    /// The gate enforces the budget (the hard cap is on).
    fn enforcing(mut self) -> Self {
        self.enforcing = true;
        self
    }

    /// Every noted call, in order.
    fn noted(&self) -> Vec<ModelCall> {
        self.noted.lock().unwrap().clone()
    }
}

#[async_trait]
impl BudgetGate for FakeGate {
    async fn cloud_verdict(&self, role: Role) -> Option<BudgetRefusal> {
        self.verdicts.lock().unwrap().get(&role).copied()
    }

    fn enforcing(&self) -> bool {
        self.enforcing
    }

    async fn note_call(&self, call: &ModelCall) {
        self.noted.lock().unwrap().push(call.clone());
    }
}

/// A router over the given chains, with a fake gate and a fake clock.
fn build(
    providers: Vec<Arc<dyn Provider>>,
    chains: Vec<(Role, Vec<String>)>,
    log: Arc<RecordingLog>,
    gate: Arc<FakeGate>,
) -> Router {
    let mut chain_map = HashMap::new();
    for (role, chain) in chains {
        chain_map.insert(role, chain);
    }
    Router::new(
        providers,
        chain_map,
        HashMap::<Role, ReasoningBudget>::new(),
        log,
        Arc::new(FakeClock::new()),
    )
    .unwrap()
    .with_budget_gate(gate)
}

/// Test 2 (first half): over the cap, the cloud provider is skipped and the role's
/// local model in the chain answers — degrade, don't break.
#[tokio::test]
async fn over_the_cap_cloud_is_skipped_and_local_answers() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let local = Arc::new(Scripted::new("local", true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let gate = FakeGate::new(HashMap::from([(Role::QuickPass, BudgetRefusal::OverCap)]));
    let router = build(
        vec![cloud.clone(), local.clone()],
        vec![(Role::QuickPass, vec!["cloud".into(), "local".into()])],
        log.clone(),
        Arc::new(gate),
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from local");
    assert_eq!(cloud.call_count(), 0, "the cloud provider was never called");
    assert_eq!(local.call_count(), 1);

    // The skip is in the call log with the budget reason; the local call after it.
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok);
    assert_eq!(calls[0].provider, "cloud");
    assert_eq!(
        calls[0].error.as_deref(),
        Some("skipped: budget: over the budget cap")
    );
    assert!(calls[1].ok);
    assert_eq!(calls[1].provider, "local");
}

/// Test 2 (second half): over the cap with no local model in the chain, the call is
/// refused with the typed `budget_spent` error — the job retries it later.
#[tokio::test]
async fn over_the_cap_without_a_local_refuses_with_the_typed_error() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let log = Arc::new(RecordingLog::default());
    let gate = FakeGate::new(HashMap::from([(Role::QuickPass, BudgetRefusal::OverCap)]));
    let router = build(
        vec![cloud.clone()],
        vec![(Role::QuickPass, vec!["cloud".into()])],
        log.clone(),
        Arc::new(gate),
    );

    let error = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ModelError::BudgetSpent { .. }),
        "the typed refusal: {error:?}"
    );
    assert_eq!(cloud.call_count(), 0);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "the skip is recorded");
    assert_eq!(
        calls[0].error.as_deref(),
        Some("skipped: budget: over the budget cap")
    );
}

/// Test 3 at the router: the verdict travels per role — a refused `Tidy` is the
/// budget's doing, the `QuickPass` call on the same gate goes through.
#[tokio::test]
async fn the_verdict_goes_per_role() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let log = Arc::new(RecordingLog::default());
    let gate = FakeGate::new(HashMap::from([(Role::Tidy, BudgetRefusal::OverCap)]));
    let router = build(
        vec![cloud.clone()],
        vec![
            (Role::Tidy, vec!["cloud".into()]),
            (Role::QuickPass, vec!["cloud".into()]),
        ],
        log,
        Arc::new(gate),
    );

    let refused = router
        .complete(ModelRequest::new(Role::Tidy, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(refused, ModelError::BudgetSpent { .. }));

    let allowed = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await;
    assert!(
        allowed.is_ok(),
        "the QuickPass call was allowed: {allowed:?}"
    );
}

/// Test 4 at the router: an unmeasurable month (unpriced cloud calls) skips the
/// cloud provider; the local model still answers.
#[tokio::test]
async fn an_unmeasurable_month_skips_cloud_and_local_answers() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let local = Arc::new(Scripted::new("local", true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let gate = FakeGate::new(HashMap::from([(
        Role::QuickPass,
        BudgetRefusal::Unmeasurable,
    )]));
    let router = build(
        vec![cloud.clone(), local.clone()],
        vec![(Role::QuickPass, vec!["cloud".into(), "local".into()])],
        log,
        Arc::new(gate),
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from local");
    assert_eq!(cloud.call_count(), 0);
}

/// The soft mode (no hard cap by default): a gate that never
/// refuses lets the cloud call through, and the answered call is noted on it.
#[tokio::test]
async fn a_soft_gate_never_refuses_and_notes_the_call() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new()));
    let router = build(
        vec![cloud.clone()],
        vec![(Role::QuickPass, vec!["cloud".into()])],
        log,
        gate.clone(),
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from cloud");
    assert_eq!(cloud.call_count(), 1);

    // The answered call is noted on the gate, as the router recorded it.
    let noted = gate.noted();
    assert_eq!(noted.len(), 1);
    assert!(noted[0].ok);
    assert_eq!(noted[0].provider, "cloud");
    assert_eq!(noted[0].cost_source, Some(CostSource::ProviderReported));
}

/// A call that reached the provider but could not be priced is noted on the gate
/// too — it does not count towards the unmeasurable month (only
/// answered ones do), but the gate still sees it, and the /status line shows it.
#[tokio::test]
async fn a_failed_unpriced_call_is_noted() {
    let cloud = Arc::new(Scripted::new(
        "cloud",
        false,
        vec![Err(ProviderError::BadResponse("garbage".into()))],
    ));
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new()));
    let router = build(
        vec![cloud.clone()],
        vec![(Role::QuickPass, vec!["cloud".into()])],
        log,
        gate.clone(),
    );

    let error = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap_err();
    // The provider failed for its own reason, not the budget: no typed refusal.
    assert!(matches!(error, ModelError::Unavailable { .. }), "{error:?}");
    let noted = gate.noted();
    assert_eq!(noted.len(), 1);
    assert!(!noted[0].ok);
    assert_eq!(noted[0].cost_source, Some(CostSource::Unpriced));
}

/// A budget refusal mixed with an outage — the cloud provider is
/// skipped for the budget, the local model is down — the call is refused with the
/// typed `BudgetSpent` (the tried list travels in the detail), not `Unavailable`:
/// a capture in that chain waits, it does not burn its attempts on a chain that
/// cannot answer.
#[tokio::test]
async fn a_budget_mixed_with_an_outage_is_still_a_budget_refusal() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let local = Arc::new(Scripted::new(
        "local",
        true,
        vec![Err(ProviderError::Unreachable("connection refused".into()))],
    ));
    let log = Arc::new(RecordingLog::default());
    let gate = FakeGate::new(HashMap::from([(Role::QuickPass, BudgetRefusal::OverCap)]));
    let router = build(
        vec![cloud.clone(), local.clone()],
        vec![(Role::QuickPass, vec!["cloud".into(), "local".into()])],
        log,
        Arc::new(gate),
    );

    let error = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ModelError::BudgetSpent { .. }),
        "the typed refusal: {error:?}"
    );
    // The tried list travels in the detail for the log.
    let ModelError::BudgetSpent { detail } = &error else {
        panic!("the typed refusal: {error:?}");
    };
    assert!(detail.contains("cloud: budget:"), "{detail}");
    assert!(detail.contains("local: unreachable"), "{detail}");
}

/// With the hard cap on, a cloud provider that cannot be priced
/// (no table entry, no manual price, not cost-reporting) is not called — skipped
/// as "budget: unpriceable" — and the local model in the chain answers
/// ("a provider that cannot be priced is not called").
#[tokio::test]
async fn an_unpriceable_cloud_provider_is_skipped_before_the_call() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]).with_model("gpt-4o"));
    let local = Arc::new(Scripted::new("local", true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new()).enforcing());
    let router = build(
        vec![cloud.clone(), local.clone()],
        vec![(Role::QuickPass, vec!["cloud".into(), "local".into()])],
        log.clone(),
        gate,
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from local");
    assert_eq!(
        cloud.call_count(),
        0,
        "the unpriceable cloud provider was never called"
    );

    // The skip is in the call log with the pre-call reason; the local call after it.
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok);
    assert_eq!(calls[0].provider, "cloud");
    assert_eq!(
        calls[0].error.as_deref(),
        Some("skipped: budget: unpriceable")
    );
    assert!(calls[1].ok);
    assert_eq!(calls[1].provider, "local");
}

/// A cost-reporting provider (OpenRouter-style) is always priced:
/// with the hard cap on it is still called, even with no price source anywhere.
#[tokio::test]
async fn a_cost_reporting_provider_is_never_unpriceable() {
    let cloud = Arc::new(
        Scripted::new("cloud", false, vec![answer("cloud")])
            .with_model("gpt-4o")
            .with_reports_cost(),
    );
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new()).enforcing());
    let router = build(
        vec![cloud.clone()],
        vec![(Role::QuickPass, vec!["cloud".into()])],
        log,
        gate,
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from cloud");
    assert_eq!(cloud.call_count(), 1);
}

/// A manual price makes the provider priceable: with the hard cap on it is called
/// even without a table entry (the manual price is a price source).
#[tokio::test]
async fn a_manual_price_makes_the_provider_priceable() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]).with_model("gpt-4o"));
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new()).enforcing());
    let mut pricing = Pricing::default();
    pricing.manual.insert(
        "cloud/gpt-4o".to_string(),
        ModelPrices {
            input_per_mtok: 1.0,
            output_per_mtok: 2.0,
        },
    );
    let mut chain_map = HashMap::new();
    chain_map.insert(Role::QuickPass, vec!["cloud".to_string()]);
    let router = Router::new(
        vec![cloud.clone()],
        chain_map,
        HashMap::<Role, ReasoningBudget>::new(),
        log,
        Arc::new(FakeClock::new()),
    )
    .unwrap()
    .with_pricing(pricing)
    .with_budget_gate(gate);

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from cloud");
    assert_eq!(cloud.call_count(), 1);
}

/// The soft mode (not enforcing): an unpriceable provider is still called — the
/// pre-call rule is a hard-cap rule, and soft mode refuses nothing.
#[tokio::test]
async fn a_soft_gate_does_not_skip_unpriceable_providers() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]).with_model("gpt-4o"));
    let log = Arc::new(RecordingLog::default());
    let gate = Arc::new(FakeGate::new(HashMap::new())); // not enforcing
    let router = build(
        vec![cloud.clone()],
        vec![(Role::QuickPass, vec!["cloud".into()])],
        log,
        gate,
    );

    let response = router
        .complete(ModelRequest::new(Role::QuickPass, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from cloud");
    assert_eq!(cloud.call_count(), 1);
}
