//! The `process_capture` job handler (ARCHITECTURE.md §5): the worker's entry point
//! for one capture — enrich → quick pass → receipt → answer → enqueue `check_capture`.
//! The named steps live in [`super::steps`]; `run` is the `JobHandler` trait method, so
//! no visibility is widened.

use super::steps::EnrichStep;
use super::{DONE_REACTION, FAILED_REACTION, ProcessCapture};
use crate::budget::clear_outage_keys;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use letopis_core::capture::CaptureStatus;
use letopis_core::job::{CapturePayload, Job};

#[async_trait]
impl JobHandler for ProcessCapture {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let payload: CapturePayload = serde_json::from_value(job.payload.clone())
            .map_err(|e| JobFailure::GiveUp(format!("the payload is not a capture id: {e}")))?;
        let id = payload.capture;
        // The user's message, when the capture came from chat: the reaction on it
        // is settled when the job ends (✅ done, ⚠️ given up); a retry leaves it.
        let source = payload.source;
        let capture = self.load(id).await?;
        // Retries are idempotent: a capture already filed or checked is done.
        if matches!(
            capture.status,
            CaptureStatus::Filed | CaptureStatus::Checked
        ) {
            self.settle(source.as_ref(), DONE_REACTION).await;
            return Ok(());
        }
        // Enrich (voice captures re-try a failed transcription); an empty voice message
        // ends the job here, and a failed voice transcription is retried or given up.
        let voice_part_failed = match self.enrich_step(job, &capture, &source).await? {
            EnrichStep::Continue { voice_part_failed } => voice_part_failed,
            EnrichStep::Ended(result) => return result,
        };
        // One `quick_pass` call → `Filing` → `ChangeSet`, with the budget-refusal and
        // outage handling on failure.
        let mut outcome = self.quick_pass_step(job, &capture, &source).await?;
        // The receipt's inputs, from the capture as it is now.
        let ctx = self
            .filed_context(&mut outcome, &capture, voice_part_failed)
            .await;
        // The one nudge for this capture, and the plan for what goes out.
        let plan = self.nudge_plan(&ctx, &outcome).await;
        // The receipt, whose message the check step folds its fixes into.
        let receipt_note = self.send_receipt(&ctx, &outcome, &plan).await;
        // The answers, the morning message and the follow-up jobs.
        self.reply_and_finish(&ctx, &outcome, &plan, receipt_note)
            .await;
        // The capture's work is done, whatever went out: settle the reaction.
        clear_outage_keys(&self.deps.store, job).await;
        self.settle(source.as_ref(), DONE_REACTION).await;
        Ok(())
    }

    /// The store gave the job up on its last attempt (the worker calls this
    /// after its `fail` succeeded): the user hears the capture was not filed.
    /// A bad payload or an unreadable capture is logged and dropped; a capture
    /// already filed or checked only settles the done reaction; one already
    /// failed was told when it failed — the warning settles the reaction, no
    /// message. Otherwise the outage keys are cleared and the capture fails
    /// with the usual message.
    async fn gave_up(&self, job: &Job, error: &str) {
        let payload: CapturePayload = match serde_json::from_value(job.payload.clone()) {
            Ok(payload) => payload,
            Err(e) => {
                tracing::warn!(
                    error = %e, job = %job.id,
                    "the given-up job's payload is not a capture"
                );
                return;
            }
        };
        let id = payload.capture;
        let source = payload.source;
        let capture = match self.load(id).await {
            Ok(capture) => capture,
            Err(e) => {
                tracing::warn!(
                    error = ?e, capture = %id,
                    "could not read the capture for the give-up"
                );
                return;
            }
        };
        match capture.status {
            CaptureStatus::Filed | CaptureStatus::Checked => {
                self.settle(source.as_ref(), DONE_REACTION).await;
            }
            CaptureStatus::Failed => {
                // A timeout may have hit while `fail` was sending: the capture
                // is already Failed and the user was told, but the reaction
                // never settled. Settle it with the warning; send no message.
                self.settle(source.as_ref(), FAILED_REACTION).await;
            }
            _ => {
                clear_outage_keys(&self.deps.store, job).await;
                self.fail(id, &capture, error, source).await;
            }
        }
    }
}
