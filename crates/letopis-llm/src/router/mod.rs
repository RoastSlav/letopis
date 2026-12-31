//! The role router: each role has an ordered chain of providers; a call
//! tries them in order, skips the ones that are backed off or not allowed, records every
//! attempt through the `ModelCallLog`, and falls down the chain. Pricing a call
//! lives in the `pricing` part and the provider back-offs in the `backoff` part.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    error::ModelError,
    item::Sensitivity,
    model::{ModelCall, ModelRequest, ModelResponse, ProviderStatus, Role, Usage},
    ports::{BudgetGate, Clock, ModelCallLog, Models},
    pricing::CostSource,
};
use tokio::sync::Mutex;

use crate::pricing::Pricing;
use crate::provider::{Provider, ReasoningBudget};

mod backoff;
mod complete;
mod pricing;

use backoff::BackOff;
use complete::ChainRun;
use pricing::TableCache;

/// Tries each role's provider chain in order, records every attempt, and falls down the
/// chain on errors. Every answered call is priced from the provider's report,
/// the LiteLLM table, a manual price or "local" — see [`Pricing`]. With a [`BudgetGate`],
/// cloud calls are checked against the monthly budget before they go out and
/// every recorded call is noted on the gate.
pub struct Router {
    providers: Vec<Arc<dyn Provider>>,
    chains: HashMap<Role, Vec<String>>,
    budgets: HashMap<Role, ReasoningBudget>,
    log: Arc<dyn ModelCallLog>,
    clock: Arc<dyn Clock>,
    back_offs: Mutex<HashMap<String, BackOff>>,
    pricing: Pricing,
    /// The parsed LiteLLM table, cached for a five-minute window;
    /// the cache lives in the `pricing` part.
    table_cache: Mutex<Option<TableCache>>,
    /// The monthly budget gate, `None` when no budget is configured:
    /// nothing is ever refused and nothing is noted.
    budget_gate: Option<Arc<dyn BudgetGate>>,
}

impl Router {
    /// New router. Every name in every chain must be one of the providers' names.
    pub fn new(
        providers: Vec<Arc<dyn Provider>>,
        chains: HashMap<Role, Vec<String>>,
        budgets: HashMap<Role, ReasoningBudget>,
        log: Arc<dyn ModelCallLog>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ModelError> {
        // Duplicate provider names would make the lookup ambiguous.
        let mut names = std::collections::HashSet::new();
        for provider in &providers {
            if !names.insert(provider.name()) {
                return Err(ModelError::Call(format!(
                    "duplicate provider name {}",
                    provider.name()
                )));
            }
        }
        for (role, chain) in &chains {
            if chain.is_empty() {
                return Err(ModelError::Call(format!(
                    "role {} has no providers",
                    role.as_str()
                )));
            }
            for name in chain {
                if !providers.iter().any(|p| p.name() == name) {
                    // the refusal never repeats the typed name
                    // ('s reason — the user may have
                    // pasted a secret into the field); the configured providers
                    // are not listed either, they are the user's own file.
                    return Err(ModelError::Call(format!(
                        "the {} chain names a provider that is not configured",
                        role.as_str()
                    )));
                }
            }
        }
        Ok(Self {
            providers,
            chains,
            budgets,
            log,
            clock,
            back_offs: Mutex::new(HashMap::new()),
            pricing: Pricing::default(),
            table_cache: Mutex::new(None),
            budget_gate: None,
        })
    }

    /// Sets what the router prices calls with: manual prices and the `kv`
    /// store the LiteLLM table is read from. Without it every call is local or
    /// unpriced.
    #[must_use]
    pub fn with_pricing(mut self, pricing: Pricing) -> Self {
        self.pricing = pricing;
        self
    }

    /// Sets the monthly budget gate: cloud calls are checked against it
    /// before they go out, and every recorded call is noted on it. Without it
    /// nothing is refused and nothing is noted.
    #[must_use]
    pub fn with_budget_gate(mut self, gate: Arc<dyn BudgetGate>) -> Self {
        self.budget_gate = Some(gate);
        self
    }

    fn provider(&self, name: &str) -> Option<&Arc<dyn Provider>> {
        self.providers.iter().find(|p| p.name() == name)
    }

    /// Records one attempt; a logging failure is a warning, never a failed call.
    /// `cost_source` is where the cost came from, `None` when the attempt has
    /// no usage. Returns the recorded call, so the monthly budget gate can
    /// be noted on it.
    #[allow(
        clippy::too_many_arguments,
        reason = "the attempt is what a `ModelCall` holds"
    )]
    async fn record(
        &self,
        request: &ModelRequest,
        provider: &str,
        model: &str,
        ok: bool,
        error: Option<String>,
        usage: Option<Usage>,
        cost_source: Option<CostSource>,
        duration_ms: u32,
    ) -> ModelCall {
        let call = ModelCall {
            // One id per attempt: the retry below reuses it, and the store's
            // `ON CONFLICT (id) DO NOTHING` keeps an ambiguous failure from
            // double-counting the call.
            id: uuid::Uuid::now_v7(),
            role: request.role,
            provider: provider.to_string(),
            model: model.to_string(),
            ok,
            error,
            usage,
            cost_source,
            duration_ms,
            sensitivity: request.sensitivity,
            at: self.clock.now(),
        };
        // A logging failure is never a failed call — but retry once, and say so loudly
        // if it fails twice: an unrecorded cloud call is a silently
        // free one, so the second failure is an error, not a warning.
        if let Err(first) = self.log.record(&call).await {
            tracing::warn!(
                provider, error = %first, "could not record the model call; retrying once"
            );
            if let Err(second) = self.log.record(&call).await {
                tracing::error!(
                    provider,
                    error = %second,
                    "could not record the model call after two attempts; the attempt is not in the log"
                );
            }
        }
        call
    }

    /// Records a skipped provider: `ok: false`, "skipped: …", no model, no time.
    async fn skip(&self, request: &ModelRequest, name: &str, why: &str) {
        self.record(
            request,
            name,
            "",
            false,
            Some(format!("skipped: {why}")),
            None,
            None,
            0,
        )
        .await;
    }

    /// A skip the chain loop makes: record it and note it in the tried list, the
    /// two every skip branch does before moving on.
    async fn skip_and_note(
        &self,
        request: &ModelRequest,
        name: &str,
        why: &str,
        tried: &mut Vec<String>,
    ) {
        self.skip(request, name, why).await;
        tried.push(format!("{name}: {why}"));
    }

    /// The time as HH:MM in the user's zone, for "backed off until …".
    fn hhmm(&self, at: Timestamp) -> String {
        at.to_zoned_datetime(self.clock.time_zone())
            .strftime("%H:%M")
            .to_string()
    }
}

#[async_trait]
impl Models for Router {
    /// One turn for the request's role, trying the role's chain in order.
    /// Every provider passes through the `complete` part's steps — its gates,
    /// its call, its answer or its failure — and when nothing answered, the
    /// part's `chain_verdict` step says why.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        // The grader never sees sensitive data: the module samples
        // only outputs whose evidence is all Normal, so a `Sensitive` Grader
        // request is a bug, not a routing question — refused outright, before any
        // provider is tried.
        if request.role == Role::Grader && request.sensitivity == Sensitivity::Sensitive {
            return Err(ModelError::Call(
                "a grader request must be Normal: sensitive data never reaches the grader".into(),
            ));
        }
        // A role with no chain is a configuration mistake, not "no model available".
        let Some(chain) = self.chains.get(&request.role) else {
            return Err(ModelError::Call(format!(
                "no providers configured for role {}",
                request.role.as_str()
            )));
        };
        let mut run = ChainRun::default();
        for name in chain {
            if let Some(response) = self.attempt(&request, name, &mut run).await {
                return Ok(response);
            }
        }
        Err(self.chain_verdict(&run).await)
    }

    /// Every provider and whether it can be used right now.
    async fn status(&self) -> Vec<ProviderStatus> {
        let mut out = Vec::with_capacity(self.providers.len());
        for provider in &self.providers {
            let until = self.backed_off_until(provider.name()).await;
            out.push(ProviderStatus {
                name: provider.name().to_string(),
                up: until.is_none(),
                trusted: provider.trusted(),
                detail: until.map(|until| format!("backed off until {}", self.hhmm(until))),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Provider, ProviderError, ProviderKind};
    use async_trait::async_trait;
    use jiff::Timestamp;
    use letopis_core::ports::Clock;
    use std::sync::Arc;

    #[derive(Clone)]
    struct FakeClock(Timestamp);
    impl Clock for FakeClock {
        fn now(&self) -> Timestamp {
            self.0
        }
        fn time_zone(&self) -> jiff::tz::TimeZone {
            jiff::tz::TimeZone::UTC
        }
    }

    struct NoopLog;
    #[async_trait]
    impl ModelCallLog for NoopLog {
        async fn record(&self, _call: &ModelCall) -> Result<(), letopis_core::error::StoreError> {
            Ok(())
        }
    }

    struct QuotaProvider {
        name: String,
        retry_after_secs: Option<u64>,
    }
    #[async_trait]
    impl Provider for QuotaProvider {
        fn name(&self) -> &str {
            &self.name
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAi
        }
        fn is_local(&self) -> bool {
            false
        }
        fn trusted(&self) -> bool {
            self.is_local()
        }
        fn supports_images(&self) -> bool {
            false
        }
        async fn complete(
            &self,
            _req: &ModelRequest,
            _budget: Option<&crate::provider::ReasoningBudget>,
        ) -> Result<ModelResponse, ProviderError> {
            Err(ProviderError::OutOfQuota {
                retry_after_secs: self.retry_after_secs,
            })
        }
    }

    fn req() -> ModelRequest {
        ModelRequest {
            role: Role::QuickPass,
            system: "s".into(),
            user: "u".into(),
            images: vec![],
            json: true,
            reasoning: false,
            sensitivity: Sensitivity::Normal,
        }
    }

    struct RefusedProvider {
        name: String,
    }
    #[async_trait]
    impl Provider for RefusedProvider {
        fn name(&self) -> &str {
            &self.name
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::OpenAi
        }
        fn is_local(&self) -> bool {
            false
        }
        fn trusted(&self) -> bool {
            self.is_local()
        }
        fn supports_images(&self) -> bool {
            false
        }
        async fn complete(
            &self,
            _req: &ModelRequest,
            _budget: Option<&crate::provider::ReasoningBudget>,
        ) -> Result<ModelResponse, ProviderError> {
            Err(ProviderError::Refused("no".into()))
        }
    }

    #[tokio::test]
    async fn sensitive_request_ignores_cloud_backoff() {
        let now: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let cloud = Arc::new(QuotaProvider {
            name: "cloud".into(),
            retry_after_secs: Some(3600),
        });
        let router = Router::new(
            vec![cloud],
            HashMap::from([(Role::QuickPass, vec!["cloud".into()])]),
            HashMap::new(),
            Arc::new(NoopLog),
            Arc::new(FakeClock(now)),
        )
        .unwrap();
        // Back the cloud provider off.
        let _ = router.complete(req()).await.unwrap_err();
        // A sensitive request has no local provider; the cloud back-off does not count.
        let mut local_req = req();
        local_req.sensitivity = Sensitivity::Sensitive;
        let err = router.complete(local_req).await.unwrap_err();
        match err {
            ModelError::Unavailable {
                tried,
                retry_at,
                backed_off,
            } => {
                assert_eq!(tried, vec!["cloud: sensitive request, model not trusted"]);
                assert_eq!(retry_at, None);
                assert!(!backed_off);
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn image_request_ignores_backoff_of_ineligible_provider() {
        let now: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let text = Arc::new(QuotaProvider {
            name: "text".into(),
            retry_after_secs: Some(3600),
        });
        let router = Router::new(
            vec![text],
            HashMap::from([(Role::QuickPass, vec!["text".into()])]),
            HashMap::new(),
            Arc::new(NoopLog),
            Arc::new(FakeClock(now)),
        )
        .unwrap();
        // Back the text provider off.
        let _ = router.complete(req()).await.unwrap_err();
        // An image request has no image-capable provider; the text back-off does not count.
        let mut image_req = req();
        image_req.images = vec![letopis_core::model::ImageInput {
            mime: "image/png".into(),
            bytes: vec![1, 2, 3],
        }];
        let err = router.complete(image_req).await.unwrap_err();
        match err {
            ModelError::Unavailable {
                tried,
                retry_at,
                backed_off,
            } => {
                assert_eq!(tried, vec!["text: no image support"]);
                assert_eq!(retry_at, None);
                assert!(!backed_off);
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
    }
    #[tokio::test]
    async fn retry_at_none_when_a_provider_failed_without_backoff() {
        let now: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let p1 = Arc::new(QuotaProvider {
            name: "a".into(),
            retry_after_secs: Some(3600),
        });
        let p2 = Arc::new(RefusedProvider { name: "b".into() });
        let router = Router::new(
            vec![p1, p2],
            HashMap::from([(Role::QuickPass, vec!["a".into(), "b".into()])]),
            HashMap::new(),
            Arc::new(NoopLog),
            Arc::new(FakeClock(now)),
        )
        .unwrap();
        let err = router.complete(req()).await.unwrap_err();
        match err {
            ModelError::Unavailable {
                tried,
                retry_at,
                backed_off,
            } => {
                assert_eq!(tried.len(), 2);
                assert!(backed_off);
                assert_eq!(retry_at, None);
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn unavailable_reports_earliest_retry_at_across_chain() {
        let now: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let p1 = Arc::new(QuotaProvider {
            name: "a".into(),
            retry_after_secs: Some(600),
        });
        let p2 = Arc::new(QuotaProvider {
            name: "b".into(),
            retry_after_secs: Some(120),
        });
        let router = Router::new(
            vec![p1, p2],
            HashMap::from([(Role::QuickPass, vec!["a".into(), "b".into()])]),
            HashMap::new(),
            Arc::new(NoopLog),
            Arc::new(FakeClock(now)),
        )
        .unwrap();
        let err = router.complete(req()).await.unwrap_err();
        match err {
            ModelError::Unavailable {
                tried,
                retry_at,
                backed_off,
            } => {
                assert_eq!(tried.len(), 2);
                assert_eq!(retry_at, Some("2026-05-13T10:02:00Z".parse().unwrap()));
                assert!(backed_off);
            }
            other => panic!("expected unavailable, got {other:?}"),
        }
    }
}
