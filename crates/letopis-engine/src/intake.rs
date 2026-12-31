//! Intake: save a capture, its files and its `process_capture` job in one
//! write, before any model runs (P1). It never waits on a model.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, FileRef, NewCapture, capture_job_key,
};
use letopis_core::error::StoreError;
use letopis_core::item::Sensitivity;
use letopis_core::job::{CapturePayload, JobKind, NewJob};
use letopis_core::ports::CaptureJob;

/// One attachment as it arrived.
pub struct Upload {
    /// The bytes, exactly as they came.
    pub bytes: Vec<u8>,
    /// MIME type, like `audio/ogg` or `image/png`.
    pub mime: String,
    /// The original file name, when there was one.
    pub name: Option<String>,
    /// Duration in seconds, when the source provides it (Discord voice notes).
    pub duration_secs: Option<f64>,
}

/// What arrived, before saving.
pub struct Incoming {
    /// Where it came from.
    pub source: CaptureSource,
    /// Exactly what was typed; empty for a bare voice note or image.
    pub text: String,
    /// Attachments, stored before the capture.
    pub uploads: Vec<Upload>,
    /// The chat channel or conversation it belongs to, when there is one.
    pub channel: Option<String>,
    /// May it leave local processing.
    pub sensitivity: Sensitivity,
    /// The message on the chat platform it arrived as, when it came from chat
    /// (the Discord intake passes it; CLI and imports pass `None`): the
    /// `process_capture` job settles the reaction on it when it finishes.
    pub message: Option<letopis_core::chat::MessageRef>,
    /// The conversation turns the text was joined from (an assistant session's owner
    /// messages); empty for everything else. Saved in the same write as the capture
    /// and its job, so a sensitive filing can raise them.
    pub source_turns: Vec<letopis_core::ids::TurnId>,
}

/// How many times a `process_capture` job may try before the queue gives up.
const MAX_ATTEMPTS: u32 = 5;

/// Saves captures, then hands them to the job queue.
pub struct Intake {
    deps: Deps,
}

impl Intake {
    /// An intake over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Saves the capture, its files, the note of its source turns and its
    /// `process_capture` job (unique key `capture:<id>`, at most [`MAX_ATTEMPTS`]
    /// attempts, run now) in one write, so a crash between them can never leave a
    /// `Pending` capture no job will process. Returns the saved capture.
    ///
    /// # Errors
    ///
    /// [`EngineError::Invalid`] when there is neither text nor an upload; the store or
    /// file errors when saving fails. Files are stored first: when one fails, no
    /// capture is saved.
    pub async fn take(&self, incoming: Incoming) -> Result<Capture, EngineError> {
        self.take_at(incoming, None).await
    }

    /// [`Intake::take`] with the time the words were said, when the source knows it (a plugin
    /// reading an old message): `None` means now.
    ///
    /// # Errors
    ///
    /// As [`Intake::take`].
    pub async fn take_at(
        &self,
        incoming: Incoming,
        said_at: Option<Timestamp>,
    ) -> Result<Capture, EngineError> {
        if incoming.text.trim().is_empty() && incoming.uploads.is_empty() {
            return Err(EngineError::Invalid("empty capture".to_string()));
        }
        let now = self.deps.clock.now();
        let mut files: Vec<FileRef> = Vec::with_capacity(incoming.uploads.len());
        for upload in &incoming.uploads {
            let mut file = self
                .deps
                .files
                .put(&upload.bytes, &upload.mime, upload.name.as_deref())
                .await?;
            file.duration_secs = upload.duration_secs;
            files.push(file);
        }
        let kind = if files.iter().any(FileRef::is_audio) {
            CaptureKind::Voice
        } else if files.iter().any(FileRef::is_image) {
            CaptureKind::Image
        } else {
            CaptureKind::Text
        };
        self.deps
            .store
            .save_capture_queued(
                NewCapture {
                    source: incoming.source,
                    kind,
                    raw_text: incoming.text,
                    files,
                    said_at: said_at.unwrap_or(now),
                    channel: incoming.channel,
                    imported_from: None,
                    sensitivity: incoming.sensitivity,
                },
                now,
                CaptureJob {
                    source: incoming.message,
                    source_turns: (!incoming.source_turns.is_empty())
                        .then(|| serde_json::json!({ "turns": incoming.source_turns })),
                    run_at: now,
                    max_attempts: MAX_ATTEMPTS,
                },
            )
            .await
            .map_err(EngineError::from)
    }

    /// Queues the normal `process_capture` job for the captures that were never
    /// processed, oldest first: the capture's own key — so a capture
    /// already queued is queued once, never twice — [`MAX_ATTEMPTS`] attempts,
    /// run at `now`, and no source message: the job's receipt and answer still
    /// go to the capture's channel, only the reaction does not. An old message
    /// is filed with the time it was said, like any late message. Returns how
    /// many jobs went in.
    ///
    /// # Errors
    ///
    /// As [`Intake::take`]: the store's errors when the read or an enqueue fails.
    pub async fn queue_unprocessed(&self, now: Timestamp) -> Result<u32, EngineError> {
        let captures = self.deps.store.unprocessed_captures(u32::MAX).await?;
        let mut queued = 0;
        for capture in &captures {
            let payload = serde_json::to_value(CapturePayload {
                capture: capture.id,
                source: None,
            })
            .map_err(|e| {
                EngineError::Store(StoreError::Backend(format!("capture payload: {e}")))
            })?;
            if self
                .deps
                .store
                .enqueue(NewJob {
                    kind: JobKind::process_capture(),
                    payload,
                    run_at: now,
                    unique_key: Some(capture_job_key(capture.id)),
                    max_attempts: MAX_ATTEMPTS,
                })
                .await
                .map_err(EngineError::from)?
                .is_some()
            {
                queued += 1;
            }
        }
        Ok(queued)
    }
}
