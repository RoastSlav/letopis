//! The sim's model-call timing: a wrapper around the model port that adds every
//! `complete` call's wall time to a shared counter, built next to the fault
//! decorators in the sim's build hook. The run's summary and the scorecard report
//! the counter: what the run spent in model calls, beside the wall time per step
//! kind the runner measures.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use letopis_core::error::ModelError;
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::ports::Models;

use letopis_engine::deps::Deps;

/// The wall time spent in model calls: one nanosecond counter, added to by every
/// wrapped call.
#[derive(Default)]
pub struct Timing {
    nanos: AtomicU64,
}

impl Timing {
    /// A zero counter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `how_long`, one model call's wall time.
    pub fn add(&self, how_long: Duration) {
        let nanos = u64::try_from(how_long.as_nanos()).unwrap_or(u64::MAX);
        self.nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    /// The wall time spent in model calls so far.
    #[must_use]
    pub fn duration(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::Relaxed))
    }
}

/// A [`Models`] whose every `complete` call's wall time goes to `timing`; the call
/// itself is the inner port's, faults and all.
pub struct TimingModels {
    inner: Arc<dyn Models>,
    timing: Arc<Timing>,
}

impl TimingModels {
    /// Wraps `inner`, timing every call into `timing`.
    #[must_use]
    pub fn new(inner: Arc<dyn Models>, timing: Arc<Timing>) -> Self {
        Self { inner, timing }
    }
}

#[async_trait]
impl Models for TimingModels {
    /// Times the call into `timing`, then gives the inner port's answer.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        let started = Instant::now();
        let outcome = self.inner.complete(request).await;
        self.timing.add(started.elapsed());
        outcome
    }

    /// The inner provider states.
    async fn status(&self) -> Vec<ProviderStatus> {
        self.inner.status().await
    }
}

/// Wraps the deps' model port over `timing` — the sim's build hook calls it next to
/// the fault wrap, so every service's model calls are timed.
#[must_use]
pub fn wrap_timing(deps: Deps, timing: Arc<Timing>) -> Deps {
    Deps {
        models: Arc::new(TimingModels::new(deps.models.clone(), timing)),
        ..deps
    }
}
