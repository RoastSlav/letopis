//! The `process_capture` job (ARCHITECTURE.md §5): enrich → quick pass → receipt to
//! the chat → answer, if the capture asked something → enqueue `check_capture`. Retries
//! are idempotent: a capture already filed or checked is skipped, so a job that runs twice
//! does nothing the second time.

mod audio;
mod buttons;
mod handler;
mod jobs;
mod notes;
mod steps;

// The apply-plan service queues the same embed job the filing path queues, with
// the same unique key and attempts; the rest of `jobs` stays private.
pub use jobs::enqueue_embed;

use crate::answer_port::Answering;
use crate::deps::Deps;
use crate::enrich::Enricher;
use crate::error::EngineError;
use crate::filing::Intent;
use crate::nudge::{self, Nudge};
use crate::quick_pass::QuickPass;
use crate::receipt;
use crate::worker::JobFailure;
use letopis_core::capture::{Capture, CaptureKind, CaptureStatus};
use letopis_core::chat::{AnswerLine, Button, ChannelRef, LineKind, MessageRef, Outbound};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::{CaptureId, RunId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Payload of the `check_capture` job: the capture that was filed, the run to check,
/// and the receipt the check folds its fixes into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckPayload {
    /// The capture.
    pub capture: CaptureId,
    /// The filing run the check step looks at.
    pub run: RunId,
    /// The receipt the filing step sent for this capture, so the check can edit it
    /// instead of sending a new message; `None` for a CLI capture (nothing was sent)
    /// and for payloads written before this field existed.
    #[serde(default)]
    pub receipt: Option<ReceiptNote>,
}

/// The receipt a filing sent, as the check step's folding target: the
/// message to edit, its text and its buttons as they went out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReceiptNote {
    /// The sent message, to edit.
    pub message: MessageRef,
    /// The receipt's text, as it was sent.
    pub text: String,
    /// The receipt's buttons, as they were sent (Undo, Add to tests…).
    pub buttons: Vec<Button>,
}

/// The line Bayun sends when a voice message had nothing in it: no
/// transcript and no text — no item, no answer, just this.
const NOTHING_HEARD: &str = "I couldn't hear anything in that voice message";

/// The reaction intake puts on the user's message while its capture waits (the
/// 👀). The job removes it when it settles the message.
pub const WATCHING_REACTION: &str = "👀";
/// The reaction that replaces the watching one when the capture's work is done:
/// a receipt, an answer, a chitchat reply and "heard nothing" all count as done.
pub const DONE_REACTION: &str = "✅";
/// The reaction that replaces the watching one when the job gives up on the
/// capture.
pub const FAILED_REACTION: &str = "⚠️";

/// The fixed reply when nothing was filed and nothing can answer:
/// every message still gets a word back, next to [`NOTHING_HEARD`].
const NOTHING_TO_FILE: &str = "Got it — nothing to file there.";

/// The error a failed voice transcription reports: the worker retries,
/// and on the last attempt the capture fails with this; the CLI
/// path returns it as a model error.
const TRANSCRIPTION_FAILED: &str = "the voice transcription failed";

/// The receipt warning when a voice capture's transcription failed but typed text
/// carried the message: the typed text was filed, the voice part
/// was not, and the receipt says so next to the filing's own warnings.
const VOICE_PART_FAILED: &str =
    "the voice part of this message could not be transcribed; only the typed text was filed";

/// What [`ProcessCapture::process_now`] returns, for the CLI to print: a capture with
/// no channel has nowhere to send the receipt and the answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessReport {
    /// The receipt text, as [`crate::receipt::receipt_text`] builds it; empty when the
    /// filing has nothing to say.
    pub receipt: String,
    /// The answer to the question the capture asked, when there was one and something
    /// could answer.
    pub answer: Option<String>,
    /// The `check_capture` payload this run queued — the same payload the queued job
    /// carries — when the filing applied a run, so a caller (`letopis capture --follow`)
    /// can run the check inline. `None` when nothing was filed.
    pub check: Option<CheckPayload>,
}

/// Runs `process_capture` end to end. The receipt and the answer go to the capture's
/// channel; a send failure is logged, not fatal. A model that is down makes the job wait
/// (`Retry`), so the reply comes late with a "from earlier" line.
pub struct ProcessCapture {
    deps: Deps,
    enricher: Enricher,
    quick: QuickPass,
    answering: Option<Arc<dyn Answering>>,
}

impl ProcessCapture {
    /// A handler over `deps`. `answering` when questions should be answered; without
    /// it, questions are filed but not answered.
    pub fn new(deps: Deps, answering: Option<Arc<dyn Answering>>) -> Self {
        Self {
            enricher: Enricher::new(deps.clone()),
            quick: QuickPass::new(deps.clone()),
            answering,
            deps,
        }
    }

    /// Loads a capture: a missing one is given up on, a store failure is retried.
    async fn load(&self, id: CaptureId) -> Result<Capture, JobFailure> {
        match self.deps.store.capture(id).await {
            Ok(Some(capture)) => Ok(capture),
            Ok(None) => Err(JobFailure::GiveUp(format!("capture {id} does not exist"))),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }

    /// Sends a message; a send failure is logged, not fatal. Returns the sent message
    /// when it went out, so a later step can edit it: the check folds
    /// its fixes into the receipt instead of sending a new message.
    async fn send(&self, outbound: Outbound) -> Option<MessageRef> {
        match self.deps.chat.send(outbound).await {
            Ok(target) => Some(target),
            Err(e) => {
                tracing::error!(error = %e, "could not send a message to the chat");
                None
            }
        }
    }

    /// Answers `question` from `capture` and sends the answer to the capture's channel;
    /// when answering fails, the user is told and the error logged. `nudge` rides on the
    /// answer as its last line with the Wake and Background buttons — stamped before the
    /// send, so an unrecorded nudge never goes out, and a failed answer carries nothing
    /// and uses nothing up. `receipt_sent` when a receipt already went out for this
    /// capture: its `heard:` line is then not repeated on the answer, and when no receipt
    /// carried it, the heard line ends the answer (the user asked to see
    /// what Bayun heard).
    async fn answer(
        &self,
        capture: &Capture,
        question: &str,
        nudge: Option<&Nudge>,
        receipt_sent: bool,
    ) {
        let Some(answerer) = &self.answering else {
            return;
        };
        let Some(channel) = capture.reply_channel() else {
            return; // nothing to reply to (a CLI or API capture).
        };
        match answerer.answer(capture, question).await {
            Ok(answer) => {
                let mut outbound = Outbound::text(ChannelRef(channel.to_string()), answer.text);
                // The typed lines ride along: the Discord adapter
                // renders estimates and ideas visibly differently.
                outbound.lines = answer.lines;
                // The heard line ends the answer when the receipt did not carry it:
                // the same line the receipt leads with, from the receipt's own function.
                // It rides the typed lines too, as the nudge line does — Discord
                // renders the lines.
                if !receipt_sent && let Some(line) = receipt::heard_line(capture) {
                    outbound.text.push_str("\n\n");
                    outbound.text.push_str(&line);
                    outbound.lines.push(AnswerLine {
                        kind: LineKind::Stored,
                        text: line,
                    });
                }
                if let Some(nudge) = nudge
                    && nudge::stamp(&self.deps, nudge, self.deps.clock.now()).await
                {
                    let line = nudge::nudge_line(nudge);
                    outbound.text.push('\n');
                    outbound.text.push_str(&line);
                    outbound.buttons = nudge::nudge_buttons(nudge);
                    // The nudge line rides the typed lines too —
                    // Discord renders the lines, and without this the nudge text
                    // would vanish while its buttons stayed.
                    outbound.lines.push(AnswerLine {
                        kind: LineKind::Stored,
                        text: line,
                    });
                }
                outbound.images = answer.images;
                self.send(outbound).await;
            }
            Err(e) => {
                tracing::error!(error = %e, question, "could not answer the question");
                self.send(Outbound::text(
                    ChannelRef(channel.to_string()),
                    "I couldn't answer that right now",
                ))
                .await;
            }
        }
    }

    /// The voice message had nothing in it — the user is told, the capture
    /// is marked filed as it stands (no run, no check), and nothing is filed or answered.
    async fn nothing_heard(&self, capture: &Capture) {
        let now = self.deps.clock.now();
        if let Err(e) = self
            .deps
            .store
            .set_capture_status(capture.id, CaptureStatus::Filed, None, now)
            .await
        {
            tracing::error!(
                error = %e, capture = %capture.id,
                "could not mark the empty voice capture filed"
            );
        }
        if let Some(channel) = capture.reply_channel() {
            self.send(Outbound::text(
                ChannelRef(channel.to_string()),
                NOTHING_HEARD,
            ))
            .await;
        }
    }

    /// Settles the reaction on the user's source message when the job ends:
    /// the watching [`WATCHING_REACTION`] off, `emoji` on — [`DONE_REACTION`] when
    /// the capture's work ended, [`FAILED_REACTION`] when the job gave up. A
    /// reaction failure is logged, never fatal. No source (CLI, import): no calls.
    async fn settle(&self, source: Option<&MessageRef>, emoji: &str) {
        let Some(source) = source else {
            return;
        };
        if let Err(e) = self.deps.chat.unreact(source, WATCHING_REACTION).await {
            tracing::warn!(error = %e, "could not remove the watching reaction");
        }
        if let Err(e) = self.deps.chat.react(source, emoji).await {
            tracing::warn!(error = %e, "could not add the result reaction");
        }
    }

    /// Marks the capture failed with the error and tells the user; the reaction on
    /// the source message goes to [`FAILED_REACTION`]. Neither the store write, the
    /// send nor a reaction failure is fatal: the job is being given up on anyway.
    async fn fail(
        &self,
        id: CaptureId,
        capture: &Capture,
        error: &str,
        source: Option<MessageRef>,
    ) {
        let now = self.deps.clock.now();
        if let Err(e) = self
            .deps
            .store
            .set_capture_status(id, CaptureStatus::Failed, Some(error.to_string()), now)
            .await
        {
            tracing::error!(error = %e, capture = %id, "could not mark the capture failed");
        }
        // Never filed, so the note of which session turns it came from has no use left.
        if let Err(e) = crate::api_session::forget_source_turns(&self.deps, id).await {
            tracing::warn!(error = %e, capture = %id, "could not drop the session turns note");
        }
        if let Some(channel) = capture.reply_channel() {
            self.send(Outbound::text(
                ChannelRef(channel.to_string()),
                format!("I saved this but couldn't file it: {error}"),
            ))
            .await;
        }
        self.settle(source.as_ref(), FAILED_REACTION).await;
    }

    /// Processes `capture_id` right now and returns the receipt and the answer, instead
    /// of sending them to a channel (the CLI's `capture` command prints them). The same
    /// steps as the job handler — enrich if needed, file, receipt, answer, and the check
    /// and embed jobs queued — but the report is returned, not sent, and there are no job
    /// attempts: a model failure is the returned error, and the capture stays where it
    /// was, so a later worker run can still retry it.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the capture does not exist or a store write fails,
    /// [`EngineError::Model`] when the model call fails, [`EngineError::File`] when a
    /// file fails.
    pub async fn process_now(&self, capture_id: CaptureId) -> Result<ProcessReport, EngineError> {
        let capture = self.load_engine(capture_id).await?;
        // Idempotent like the handler: a capture already filed or checked is done.
        if matches!(
            capture.status,
            CaptureStatus::Filed | CaptureStatus::Checked
        ) {
            return Ok(ProcessReport {
                receipt: String::new(),
                answer: None,
                check: None,
            });
        }
        if capture.status != CaptureStatus::Enriched {
            self.enricher.enrich(capture_id).await?;
        }
        // A voice message with nothing in it — say so and end it here.
        let enriched = self.load_engine(capture_id).await?;
        let audio_secs = self.audio_duration_secs(&enriched).await;
        if audio::silence_not_speech(&enriched, audio_secs) {
            let now = self.deps.clock.now();
            self.deps
                .store
                .set_capture_status(capture_id, CaptureStatus::Filed, None, now)
                .await?;
            return Ok(ProcessReport {
                receipt: NOTHING_HEARD.to_string(),
                answer: None,
                check: None,
            });
        }
        // A voice capture whose transcription failed (no transcript at
        // all) is not "heard nothing" — report the failure instead of filing an empty
        // capture; the worker retries the job, and the CLI sees the error.
        if enriched.input.kind == CaptureKind::Voice && enriched.enrichment.transcript.is_none() {
            return Err(EngineError::Model(ModelError::Call(
                TRANSCRIPTION_FAILED.to_string(),
            )));
        }
        let outcome = self.quick.file(capture_id).await?;
        let now = self.deps.clock.now();
        let tz = self.deps.clock.time_zone();
        // The level the capture had when it was filed: the filing may raise the capture
        // afterwards, and the receipt's lock marks only what it raised above this.
        let filed_level = capture.input.sensitivity;
        // The capture as it is after filing (the transcript may be new); a store blip
        // here must not lose the receipt, so the one from the start is the fallback.
        let capture = match self.load_engine(capture_id).await {
            Ok(capture) => capture,
            Err(e) => {
                tracing::error!(
                    error = %e, capture = %capture_id,
                    "could not reload the capture after filing; using the one from the start of the run"
                );
                capture
            }
        };
        let created = match &outcome.run {
            Some(run) => notes::created_notes(&self.deps, run, filed_level)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!(error = %e, "could not read the run's changes for the receipt");
                    Vec::new()
                }),
            None => Vec::new(),
        };
        // The morning message rides on the first message of the day, as the
        // job handler queues it, so the queue ends in the same state either way.
        crate::morning::maybe_enqueue_first_message(&self.deps, &capture, now).await;
        // The answer, when the message asked something and something can answer it; a
        // failure is logged, not fatal — the receipt still goes out.
        let answer = if matches!(outcome.summary.intent, Intent::Question | Intent::Both)
            && let Some(question) = &outcome.summary.question
            && let Some(answerer) = &self.answering
        {
            match answerer.answer(&capture, question).await {
                Ok(answer) => Some(answer.text),
                Err(e) => {
                    tracing::error!(error = %e, question, "could not answer the question");
                    None
                }
            }
        } else {
            None
        };
        // The one nudge for this capture: the receipt carries it when there is
        // one, the answer when there is none, and a capture with neither gets no nudge —
        // the skipped lookup keeps nothing used up silently. The hits are the
        // filing's own search. The nudge is stamped when it is carried, as the
        // job handler stamps it. A lookup failure is logged, not fatal.
        let base = receipt::receipt_text(&capture, &outcome, &created, now, &tz);
        // Neither a run nor a question: nothing to match, so the lookup is skipped
        // entirely.
        let nudge = if (outcome.run.is_some() || outcome.summary.question.is_some())
            && (!base.is_empty() || answer.is_some())
        {
            let picked = match nudge::find(
                &self.deps,
                outcome.run.as_ref(),
                &outcome.summary.search_hits,
            )
            .await
            {
                Ok(picked) => picked,
                Err(e) => {
                    tracing::error!(error = %e, capture = %capture_id, "could not look for a nudge");
                    None
                }
            };
            let mut stamped = None;
            if let Some(nudge) = &picked
                && nudge::stamp(&self.deps, nudge, now).await
            {
                stamped = Some(nudge.clone());
            }
            stamped
        } else {
            None
        };
        let (receipt, answer) = match &nudge {
            None => (base, answer),
            Some(nudge) if !base.is_empty() => {
                (format!("{}\n{}", base, nudge::nudge_line(nudge)), answer)
            }
            Some(nudge) => {
                let line = nudge::nudge_line(nudge);
                (
                    String::new(),
                    Some(match answer {
                        Some(answer) => format!("{answer}\n{line}"),
                        None => line,
                    }),
                )
            }
        };
        // The check step and the embed job, as the handler queues them, so the queue ends
        // in the same state whether the CLI or the worker processed the capture. Nothing
        // was sent here, so the check has no receipt to fold into. The payload rides in
        // the report too, so `--follow` can run the check inline: the queued job then
        // finds the capture already checked and does nothing.
        let check = match &outcome.run {
            Some(run) => {
                jobs::enqueue_check(&self.deps, capture_id, run.run, None, now).await;
                Some(CheckPayload {
                    capture: capture_id,
                    run: run.run,
                    receipt: None,
                })
            }
            None => None,
        };
        if outcome.run.is_some() {
            jobs::enqueue_embed(&self.deps, now).await;
        }
        crate::vault_export::enqueue_vault_now(&self.deps, now).await;
        Ok(ProcessReport {
            receipt,
            answer,
            check,
        })
    }

    /// Loads a capture as an [`EngineError`]: missing is `NotFound`, a store failure is
    /// that failure.
    async fn load_engine(&self, id: CaptureId) -> Result<Capture, EngineError> {
        self.deps
            .store
            .capture(id)
            .await?
            .ok_or_else(|| EngineError::Store(StoreError::NotFound(format!("capture {id}"))))
    }
}
