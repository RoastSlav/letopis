use super::CheckCapture;
use crate::budget::{
    budget_wait_until, clear_outage_keys, is_budget_refusal, outage_wait_expired, outage_wait_until,
};
use crate::error::EngineError;
use crate::process::CheckPayload;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use letopis_core::error::ModelError;
use letopis_core::job::Job;

#[async_trait]
impl JobHandler for CheckCapture {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let payload: CheckPayload = serde_json::from_value(job.payload.clone())
            .map_err(|e| JobFailure::GiveUp(format!("the payload is not a check payload: {e}")))?;
        match self.check(payload.clone()).await {
            Ok(_) => {
                clear_outage_keys(&self.deps.store, job).await;
                Ok(())
            }
            // The monthly budget refused the call: the job
            // waits in the queue and comes back an hour later, without burning an
            // attempt.
            Err(e) if is_budget_refusal(&e) => {
                Err(JobFailure::Wait(budget_wait_until(self.deps.clock.now())))
            }
            // A backed-off provider outage waits until it comes back, without
            // burning an attempt. After a full day from this job's first wait, give up.
            // Skip-only/refused chains keep the normal retry/give-up path.
            Err(EngineError::Model(ModelError::Unavailable {
                tried,
                retry_at,
                backed_off,
            })) => {
                let now = self.deps.clock.now();
                if backed_off || retry_at.is_some() {
                    let first_wait_key = format!("outage:first_wait:{}", job.id);
                    let first_wait = match self.deps.store.kv_get(&first_wait_key).await {
                        Ok(Some(v)) => v
                            .as_str()
                            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                            .unwrap_or(now),
                        Ok(None) => {
                            let _ = self
                                .deps
                                .store
                                .kv_set(&first_wait_key, &serde_json::json!(now.to_string()))
                                .await;
                            now
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                key = %first_wait_key,
                                "could not read outage first-wait time; retrying instead of waiting"
                            );
                            if job.attempt >= job.max_attempts {
                                clear_outage_keys(&self.deps.store, job).await;
                                return Err(JobFailure::GiveUp(format!(
                                    "no model available (tried: {})",
                                    tried.join(", ")
                                )));
                            }
                            return Err(JobFailure::Retry(format!(
                                "no model available (tried: {})",
                                tried.join(", ")
                            )));
                        }
                    };
                    if outage_wait_expired(first_wait, now) {
                        clear_outage_keys(&self.deps.store, job).await;
                        return Err(JobFailure::GiveUp(format!(
                            "no model available (tried: {})",
                            tried.join(", ")
                        )));
                    }
                    let wait_key = format!("outage:waits:{}", job.id);
                    let waits = match self.deps.store.kv_get(&wait_key).await {
                        Ok(Some(v)) => v.as_u64().unwrap_or(0) as u32,
                        _ => 0,
                    };
                    let wait_number = waits.saturating_add(1);
                    let _ = self
                        .deps
                        .store
                        .kv_set(&wait_key, &serde_json::json!(wait_number))
                        .await;
                    tracing::warn!(
                        ?tried,
                        ?retry_at,
                        wait_number,
                        "no model available; check_capture will wait"
                    );
                    return Err(JobFailure::Wait(outage_wait_until(
                        now,
                        retry_at,
                        wait_number,
                    )));
                }
                Err(JobFailure::Retry(format!(
                    "no model available (tried: {})",
                    tried.join(", ")
                )))
            }
            // A broken payload or prompt is a bug; everything else may yet succeed.
            Err(EngineError::Invalid(error)) => {
                clear_outage_keys(&self.deps.store, job).await;
                Err(JobFailure::GiveUp(error))
            }
            Err(e) => {
                if job.attempt >= job.max_attempts {
                    clear_outage_keys(&self.deps.store, job).await;
                    Err(JobFailure::GiveUp(e.to_string()))
                } else {
                    Err(JobFailure::Retry(e.to_string()))
                }
            }
        }
    }
}
