//! The `describe_images` job: an image whose description failed during
//! enrichment is described again on its own retry — at most one job per capture, an
//! hour out, five attempts. The retry reads the capture when it runs, so it uses the
//! level and the images of that moment; an image that got its note meanwhile is not
//! described twice. The capture's old `error` text stays (history); nothing goes to
//! the user, and no owner text goes into a log line or a job error.

use crate::budget::{budget_wait_until, is_budget_refusal, outage_wait_expired, outage_wait_until};
use crate::deps::Deps;
use crate::enrich::Enricher;
use crate::error::EngineError;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::ModelError;
use letopis_core::job::{CapturePayload, Job};

/// Describes the images of one capture that have no note, at the capture's current
/// sensitivity, and stores each note with
/// [`CaptureRepo::add_image_note`](letopis_core::ports::CaptureRepo::add_image_note) —
/// the capture's status, error and `processed_at` stay as they are.
pub struct DescribeImages {
    deps: Deps,
    enricher: Enricher,
}

impl DescribeImages {
    /// A handler over `deps`.
    pub fn new(deps: Deps) -> Self {
        let enricher = Enricher::new(deps.clone());
        Self { deps, enricher }
    }

    /// The outcome for one description failure, decided by the first failure after
    /// every image was tried: a budget refusal waits an hour without burning an
    /// attempt; a backed-off or retry-time outage waits until the provider says it
    /// may come back — or is given up once the capture has waited past the cap;
    /// anything else, a file read failure included, retries.
    fn outcome(&self, error: EngineError, saved_at: Timestamp) -> JobFailure {
        if is_budget_refusal(&error) {
            return JobFailure::Wait(budget_wait_until(self.deps.clock.now()));
        }
        if let EngineError::Model(ModelError::Unavailable {
            retry_at,
            backed_off,
            ..
        }) = &error
            && (*backed_off || retry_at.is_some())
        {
            let now = self.deps.clock.now();
            if outage_wait_expired(saved_at, now) {
                return JobFailure::GiveUp(error.to_string());
            }
            return JobFailure::Wait(outage_wait_until(now, *retry_at, 1));
        }
        JobFailure::Retry(error.to_string())
    }
}

#[async_trait]
impl JobHandler for DescribeImages {
    /// Describes every image file with no note. Missing capture or bad payload →
    /// `GiveUp`; a store failure → `Retry`; nothing missing → `Ok` with no model
    /// call. After any success the vault catches up.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let payload: CapturePayload = serde_json::from_value(job.payload.clone())
            .map_err(|e| JobFailure::GiveUp(format!("the payload is not a capture id: {e}")))?;
        let id = payload.capture;
        let capture = match self.deps.store.capture(id).await {
            Ok(Some(capture)) => capture,
            Ok(None) => return Err(JobFailure::GiveUp(format!("capture {id} is gone"))),
            Err(e) => return Err(JobFailure::Retry(e.to_string())),
        };
        let missing: Vec<_> = capture
            .input
            .files
            .iter()
            .filter(|file| {
                file.is_image()
                    && !capture
                        .enrichment
                        .images
                        .iter()
                        .any(|note| note.sha256 == file.sha256)
            })
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let mut described = false;
        let mut first_failure: Option<EngineError> = None;
        for file in &missing {
            match self.enricher.describe(&capture, file).await {
                Ok(note) => {
                    if let Err(e) = self.deps.store.add_image_note(id, &note).await {
                        return Err(JobFailure::Retry(e.to_string()));
                    }
                    described = true;
                }
                Err(e) => {
                    if first_failure.is_none() {
                        first_failure = Some(e);
                    }
                }
            }
        }
        if described {
            crate::vault_export::enqueue_vault_now(&self.deps, self.deps.clock.now()).await;
        }
        match first_failure {
            Some(error) => Err(self.outcome(error, capture.saved_at)),
            None => Ok(()),
        }
    }
}
