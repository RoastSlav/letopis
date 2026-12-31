//! The named steps of the `process_capture` job ([`super::handler`]), split out so the
//! handler stays readable: the enrichment ([`ProcessCapture::enrich_step`]), the
//! quick pass with its budget and outage handling ([`ProcessCapture::quick_pass_step`]),
//! the receipt's inputs ([`ProcessCapture::filed_context`]), the nudge and receipt/answer
//! plan ([`ProcessCapture::nudge_plan`]), the receipt's send ([`ProcessCapture::send_receipt`])
//! and the answers, follow-up jobs ([`ProcessCapture::reply_and_finish`]). The behaviour is
//! exactly what the handler ran before the split: same texts, same logs, same order of
//! writes, same error values.

use super::audio;
use super::{
    DONE_REACTION, NOTHING_TO_FILE, ProcessCapture, ReceiptNote, TRANSCRIPTION_FAILED,
    VOICE_PART_FAILED, buttons, jobs, notes,
};
use crate::budget::{
    budget_wait_until, clear_outage_keys, is_budget_refusal, outage_wait_expired, outage_wait_until,
};
use crate::error::EngineError;
use crate::filing::Intent;
use crate::nudge::{self, Nudge};
use crate::quick_pass::FilingOutcome;
use crate::receipt::{self, CreatedNote};
use crate::worker::JobFailure;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::capture::{Capture, CaptureKind, CaptureStatus};
use letopis_core::chat::{ChannelRef, MessageRef, Outbound};
use letopis_core::error::ModelError;
use letopis_core::job::Job;

/// What the enrichment step ends with: go on to the quick pass (carrying whether the
/// voice part failed while its typed text carries the filing), or the job ends here —
/// done (an empty voice message) or given up (the voice transcription failed on the
/// last attempt); the handler returns this result.
pub(super) enum EnrichStep {
    /// Enrichment is done; the quick pass runs next.
    Continue {
        /// When the voice transcription failed but the typed text carries the filing;
        /// the receipt then warns about the voice part.
        voice_part_failed: bool,
    },
    /// The job ends here, with this result.
    Ended(Result<(), JobFailure>),
}

/// The receipt's inputs, gathered after filing: the capture as it is now, the created
/// items for the receipt, and the clock's now and zone the receipt, the nudge and the
/// follow-up jobs use.
pub(super) struct FiledContext {
    /// The capture after filing; the one from the start of the run when the reload fails.
    pub capture: Capture,
    /// The created items of the filing's run, as the receipt shows them.
    pub created: Vec<CreatedNote>,
    /// The clock's now.
    pub now: Timestamp,
    /// The user's time zone.
    pub tz: TimeZone,
}

/// The nudge and receipt/answer plan for one capture: the question to answer (when the
/// message asked one and something can answer), whether a receipt will go out, the one
/// nudge found for this capture, and whether the receipt carries it (stamped).
pub(super) struct NudgePlan<'a> {
    /// The question the message asked, when it asked one and something can answer.
    pub question: Option<&'a str>,
    /// When an answer will go out for the question.
    pub will_answer: bool,
    /// When a receipt will go out for the filing.
    pub will_receipt: bool,
    /// The one nudge found for this capture, when there was one to find.
    pub nudge: Option<Nudge>,
    /// When the receipt carries the nudge: there is a receipt and the stamp landed.
    pub carried: bool,
}

impl ProcessCapture {
    /// The enrichment step: a voice capture is enriched again when a previous attempt
    /// left no transcript, any other capture only when it is not enriched yet. An empty
    /// voice message is answered "heard nothing" and the job ends; a voice capture whose
    /// transcription failed is filed from its typed text when it has some
    /// ([`EnrichStep::Continue`]), otherwise retried — and given up on the last attempt.
    pub(super) async fn enrich_step(
        &self,
        job: &Job,
        capture: &Capture,
        source: &Option<MessageRef>,
    ) -> Result<EnrichStep, JobFailure> {
        let id = capture.id;
        // A voice message with nothing in it — say so and end it here:
        // no filing, no answer, no check. Only a voice capture can have a transcript;
        // the capture is reloaded when it was just enriched (its transcript is new).
        if capture.input.kind == CaptureKind::Voice {
            // Enrich again when a previous attempt left no transcript —
            // a failed transcription leaves `transcript = None`, so a retry actually
            // tries the transcription again instead of giving up on an empty capture.
            let needs_enrich = capture.status != CaptureStatus::Enriched
                || capture.enrichment.transcript.is_none();
            let enriched = if needs_enrich {
                self.enricher
                    .enrich(id)
                    .await
                    .map_err(|e| JobFailure::Retry(e.to_string()))?;
                self.load(id).await?
            } else {
                capture.clone()
            };
            let audio_secs = self.audio_duration_secs(&enriched).await;
            if audio::silence_not_speech(&enriched, audio_secs) {
                self.nothing_heard(&enriched).await;
                self.settle(source.as_ref(), DONE_REACTION).await;
                return Ok(EnrichStep::Ended(Ok(())));
            }
            // A voice capture whose transcription failed
            // (no transcript at all) is not "heard nothing". When the message also carries
            // typed text, that text carries the filing: the capture is filed from it and
            // the receipt warns about the voice part, instead of retrying the whole
            // capture. With nothing but the voice, the job retries — and on the last
            // attempt the capture fails and the user is told, exactly as
            // the quick-pass path does, so an outage never drops a voice capture silently.
            if enriched.enrichment.transcript.is_none() {
                if !enriched.input.raw_text.trim().is_empty() {
                    return Ok(EnrichStep::Continue {
                        voice_part_failed: true,
                    });
                }
                let error = TRANSCRIPTION_FAILED.to_string();
                if job.attempt >= job.max_attempts {
                    clear_outage_keys(&self.deps.store, job).await;
                    self.fail(id, capture, &error, source.clone()).await;
                    return Ok(EnrichStep::Ended(Err(JobFailure::GiveUp(error))));
                }
                return Err(JobFailure::Retry(format!("{error}; will try again")));
            }
            return Ok(EnrichStep::Continue {
                voice_part_failed: false,
            });
        }
        if capture.status != CaptureStatus::Enriched {
            self.enricher
                .enrich(id)
                .await
                .map_err(|e| JobFailure::Retry(e.to_string()))?;
        }
        Ok(EnrichStep::Continue {
            voice_part_failed: false,
        })
    }

    /// The quick pass over the capture, with the handler's failure handling: a budget
    /// refusal waits without burning an attempt; a backed-off provider outage
    /// waits until it comes back, and after a full day of waiting gives up like a
    /// normal last attempt; the last attempt fails the capture and tells the user, so
    /// a long outage never drops a capture silently.
    pub(super) async fn quick_pass_step(
        &self,
        job: &Job,
        capture: &Capture,
        source: &Option<MessageRef>,
    ) -> Result<FilingOutcome, JobFailure> {
        let id = capture.id;
        match self.quick.file(id).await {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                // A budget refusal is not an outage: the
                // capture waits in the queue and comes back an hour later, without
                // burning an attempt, even on the last one.
                if is_budget_refusal(&e) {
                    return Err(JobFailure::Wait(budget_wait_until(self.deps.clock.now())));
                }
                // A backed-off provider outage waits until it comes back, without
                // burning an attempt and without telling the user. After a full day of
                // waiting, give up like a normal last attempt. Skip-only/refused chains
                // are not outages: they keep the normal retry/give-up path.
                if let EngineError::Model(ModelError::Unavailable {
                    tried,
                    retry_at,
                    backed_off,
                }) = &e
                {
                    if *backed_off || retry_at.is_some() {
                        let now = self.deps.clock.now();
                        if outage_wait_expired(capture.saved_at, now) {
                            let error = e.to_string();
                            clear_outage_keys(&self.deps.store, job).await;
                            self.fail(id, capture, &error, source.clone()).await;
                            return Err(JobFailure::GiveUp(error));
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
                            "no model available; process_capture will wait"
                        );
                        return Err(JobFailure::Wait(outage_wait_until(
                            now,
                            *retry_at,
                            wait_number,
                        )));
                    }
                    tracing::warn!(?tried, "no model available; process_capture will retry");
                }
                if job.attempt >= job.max_attempts {
                    let error = e.to_string();
                    clear_outage_keys(&self.deps.store, job).await;
                    self.fail(id, capture, &error, source.clone()).await;
                    return Err(JobFailure::GiveUp(error));
                }
                Err(JobFailure::Retry(e.to_string()))
            }
        }
    }

    /// The receipt's inputs: the voice-part warning when it applies, the level the
    /// capture had when it was filed, the capture as it is now (a store blip falls back
    /// to the one from the start of the run), the clock, and the run's created items.
    pub(super) async fn filed_context(
        &self,
        outcome: &mut FilingOutcome,
        capture: &Capture,
        voice_part_failed: bool,
    ) -> FiledContext {
        // The voice part could not be transcribed but the typed
        // text was filed; the receipt carries that as a warning, next to the filing's own.
        if voice_part_failed {
            outcome.summary.warnings.push(VOICE_PART_FAILED.to_string());
        }
        // The level the capture had when it was filed: the filing may raise the capture
        // afterwards, and the receipt's lock marks only what it raised above this.
        let filed_level = capture.input.sensitivity;
        // The receipt, from the capture as it is now (the transcript may be new). A store
        // blip here must not lose the receipt or the check: on failure, log it and use the
        // capture loaded at the start of the run (its input is the same).
        let capture = match self.load(capture.id).await {
            Ok(capture) => capture,
            Err(e) => {
                tracing::error!(
                    error = ?e, capture = %capture.id,
                    "could not reload the capture after filing; using the one from the start of the run"
                );
                capture.clone()
            }
        };
        let now = self.deps.clock.now();
        let tz = self.deps.clock.time_zone();
        let created = match &outcome.run {
            Some(run) => notes::created_notes(&self.deps, run, filed_level)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = %e, "could not read the run's changes for the receipt");
                    Vec::new()
                }),
            None => Vec::new(),
        };
        FiledContext {
            capture,
            created,
            now,
            tz,
        }
    }

    /// The one nudge for this capture, and the plan that decides what goes out: the
    /// question to answer, whether a receipt will go out, the nudge lookup and the
    /// stamp the receipt carries. A lookup failure is logged, not fatal — the receipt
    /// still goes out.
    pub(super) async fn nudge_plan<'a>(
        &self,
        ctx: &'a FiledContext,
        outcome: &'a FilingOutcome,
    ) -> NudgePlan<'a> {
        // The one nudge for this capture. Only a receipt or an answer can carry
        // it, so the lookup happens only when one of them will go out: chitchat, a
        // capture with no channel, or a question nobody answers gets no nudge, and the
        // skipped lookup keeps `mark_nudged` from using up an item silently. The
        // hits are the filing's own search, carried in its summary. A lookup
        // failure is logged, not fatal — the receipt still goes out.
        let question = match outcome.summary.intent {
            Intent::Question | Intent::Both => outcome.summary.question.as_deref(),
            _ => None,
        };
        let will_answer = question.is_some() && self.answering.is_some();
        let will_receipt =
            receipt::receipt(&ctx.capture, outcome, &ctx.created, ctx.now, &ctx.tz).is_some();
        // Neither a run nor a question: nothing filed and nothing asked — nothing to
        // match, so the lookup is skipped entirely.
        let nudge = if (outcome.run.is_some() || question.is_some())
            && ctx.capture.reply_channel().is_some()
            && (will_receipt || will_answer)
        {
            match nudge::find(
                &self.deps,
                outcome.run.as_ref(),
                &outcome.summary.search_hits,
            )
            .await
            {
                Ok(nudge) => nudge,
                Err(e) => {
                    tracing::error!(error = %e, capture = %ctx.capture.id, "could not look for a nudge");
                    None
                }
            }
        } else {
            None
        };
        // The receipt carries the nudge when there is a receipt and the stamp lands: an
        // unrecorded nudge must not go out; a failed stamp sends the receipt
        // without it.
        let mut carried = false;
        if will_receipt
            && let Some(nudge) = &nudge
            && nudge::stamp(&self.deps, nudge, ctx.now).await
        {
            carried = true;
        }
        NudgePlan {
            question,
            will_answer,
            will_receipt,
            nudge,
            carried,
        }
    }

    /// The receipt's send: the message with the "Add to tests" button when the filing
    /// corrected an earlier model-made item (a failed check is logged and sends the
    /// receipt without the button), and the note the check step folds its fixes into.
    pub(super) async fn send_receipt(
        &self,
        ctx: &FiledContext,
        outcome: &FilingOutcome,
        plan: &NudgePlan<'_>,
    ) -> Option<ReceiptNote> {
        // The receipt's message is the check step's folding target —
        // the check edits it instead of sending a new message.
        let receipt_nudge = if plan.carried {
            plan.nudge.as_ref()
        } else {
            None
        };
        if let Some(mut outbound) = receipt::receipt_with_nudge(
            &ctx.capture,
            outcome,
            &ctx.created,
            receipt_nudge,
            ctx.now,
            &ctx.tz,
        ) {
            // A filing run that corrected an earlier model-made item offers
            // "Add to tests" on its receipt (process::buttons); a failed check is
            // logged and sends the receipt without the button.
            if let Some(run) = &outcome.run
                && let Some(button) = buttons::add_to_tests(&self.deps, ctx.capture.id, run).await
            {
                outbound.buttons.push(button);
            }
            let text = outbound.text.clone();
            let buttons = outbound.buttons.clone();
            if let Some(target) = self.send(outbound).await {
                return Some(ReceiptNote {
                    message: target,
                    text,
                    buttons,
                });
            }
        }
        None
    }

    /// The answers and the ending: the morning message, the answer to the question
    /// (when one goes out), the conversational reply when neither a receipt nor an
    /// answer went out, and the check, embed and vault jobs.
    pub(super) async fn reply_and_finish(
        &self,
        ctx: &FiledContext,
        outcome: &FilingOutcome,
        plan: &NudgePlan<'_>,
        receipt_note: Option<ReceiptNote>,
    ) {
        // The morning message rides on the first message of the day.
        crate::morning::maybe_enqueue_first_message(&self.deps, &ctx.capture, ctx.now).await;
        // The answer, when the message asked something and something can answer it; the
        // nudge rides on it only when the receipt did not carry it. `answer` stamps it
        // only when the answer goes out — a failed answer carries nothing and uses
        // nothing up. A receipt that went out already carried the heard line, so the
        // answer does not repeat it.
        let receipt_sent = receipt_note.is_some();
        if plan.will_answer
            && let Some(question) = plan.question
        {
            let answer_nudge = if plan.carried {
                None
            } else {
                plan.nudge.as_ref()
            };
            self.answer(&ctx.capture, question, answer_nudge, receipt_sent)
                .await;
        }
        // Every message gets a reply: when neither a receipt nor an answer went
        // out and the message has a channel to reply on, say something — chitchat and a
        // capture that filed nothing get a conversational reply through the answerer,
        // with the message's own text (the transcript for a voice note) as the question
        // and no nudge; with nothing that can answer, the fixed line. A failed answer
        // keeps its own "couldn't answer" message. A capture that filed nothing also
        // gets this reply after its "nothing filed" receipt.
        let nothing_filed = outcome.run.is_none()
            && outcome.learned.is_empty()
            && outcome.word_fixes.is_empty()
            && outcome.summary.warnings.is_empty();
        let capture_nothing_filed =
            nothing_filed && matches!(outcome.summary.intent, Intent::Capture);
        if (!plan.will_receipt || capture_nothing_filed)
            && !plan.will_answer
            && let Some(channel) = ctx.capture.reply_channel()
        {
            if self.answering.is_some() {
                self.answer(
                    &ctx.capture,
                    &ctx.capture.text_for_search(),
                    None,
                    receipt_sent,
                )
                .await;
            } else {
                self.send(Outbound::text(
                    ChannelRef(channel.to_string()),
                    NOTHING_TO_FILE,
                ))
                .await;
            }
        }
        // The check step, after the reply.
        if let Some(run) = &outcome.run {
            jobs::enqueue_check(&self.deps, ctx.capture.id, run.run, receipt_note, ctx.now).await;
        }
        // The embed job, so the filing's new items get vectors soon.
        if outcome.run.is_some() {
            jobs::enqueue_embed(&self.deps, ctx.now).await;
        }
        // The vault catches up with what just changed.
        crate::vault_export::enqueue_vault_now(&self.deps, ctx.now).await;
    }
}
