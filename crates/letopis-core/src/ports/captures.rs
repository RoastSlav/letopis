//! The capture port: [`CaptureRepo`].

use crate::capture::{Capture, CaptureStatus, Enrichment, ImageNote, NewCapture};
use crate::error::StoreError;
use crate::ids::CaptureId;
use async_trait::async_trait;
use jiff::Timestamp;

/// The `process_capture` job saved in the same write as its capture:
/// the store builds the payload from [`crate::job::CapturePayload`], the kind
/// `process_capture`, and the unique key [`crate::capture::capture_job_key`].
#[derive(Debug, Clone)]
pub struct CaptureJob {
    /// The source message on the chat platform, when the capture came from chat:
    /// the job settles the reaction on it when it finishes. `None` for CLI and
    /// imports, and for captures a command queued after the fact.
    pub source: Option<crate::chat::MessageRef>,
    /// The note of the source turns the capture was joined from, when
    /// there are any: stored in `kv` under
    /// [`crate::capture::source_turns_key`], raised by a sensitive filing.
    pub source_turns: Option<serde_json::Value>,
    /// When the job runs.
    pub run_at: Timestamp,
    /// How many attempts before the queue gives up.
    pub max_attempts: u32,
}

/// Captures: saved first, enriched later, never changed otherwise.
#[async_trait]
pub trait CaptureRepo: Send + Sync {
    /// Saves a new capture with status `Pending`.
    async fn save_capture(&self, capture: NewCapture, at: Timestamp)
    -> Result<Capture, StoreError>;
    /// Saves the capture and its files, the note of its source turns and its
    /// `process_capture` job in **one write**: capture, files, note and
    /// job commit together, so a crash between them can never leave a `Pending`
    /// capture that no job will ever process.
    ///
    /// # Errors
    ///
    /// The store's errors; a `max_attempts` the database refuses (it must be
    /// greater than zero) fails the whole write and saves nothing.
    async fn save_capture_queued(
        &self,
        capture: NewCapture,
        at: Timestamp,
        job: CaptureJob,
    ) -> Result<Capture, StoreError>;
    /// One capture.
    async fn capture(&self, id: CaptureId) -> Result<Option<Capture>, StoreError>;
    /// Several captures at once, in the order asked, skipping unknown ids: the filing
    /// reads the candidates' captures for its date guard in one query,
    /// not one per candidate. The default loops [`capture`](Self::capture); the real
    /// stores override it with one bulk query.
    async fn captures_by_ids(&self, ids: &[CaptureId]) -> Result<Vec<Capture>, StoreError> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(capture) = self.capture(*id).await? {
                out.push(capture);
            }
        }
        Ok(out)
    }
    /// Stores what enrichment found (replaces earlier enrichment). The status, error and
    /// `processed_at` are untouched; use `set_capture_status`.
    async fn set_enrichment(&self, id: CaptureId, e: &Enrichment) -> Result<(), StoreError>;
    /// Appends an image note to the enrichment's images, replacing any note with the
    /// same `sha256`; status, error and `processed_at` stay as they are — the note
    /// lands on a capture that is already filed, without moving it. Unknown id →
    /// [`StoreError::NotFound`].
    async fn add_image_note(&self, id: CaptureId, note: &ImageNote) -> Result<(), StoreError>;
    /// Sets the status, with an error message for `Failed`, and `processed_at`.
    async fn set_capture_status(
        &self,
        id: CaptureId,
        status: CaptureStatus,
        error: Option<String>,
        at: Timestamp,
    ) -> Result<(), StoreError>;
    /// Captures said at or after `since`, newest first.
    async fn recent_captures(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError>;
    /// The `(id, imported_from)` of every capture whose `imported_from` starts with
    /// `prefix`, newest said first (`said_at`, then id, descending) like
    /// [`recent_captures`](Self::recent_captures): the import's rerun read — the marker
    /// and the `spike:<id>` captures in one bounded query. `prefix` is plain text,
    /// `%` and `_` among them.
    async fn imported_captures(&self, prefix: &str)
    -> Result<Vec<(CaptureId, String)>, StoreError>;
    /// Captures **saved** at or after `since` (by `saved_at`, not `said_at`), newest
    /// first. The wake gate uses it: a capture said before the watermark
    /// but saved after it — a delayed voice note, a forward, an import — still counts as
    /// new activity.
    async fn captures_saved_since(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError>;
    /// The captures that were **never processed**, decided by state
    /// only, never by age: status `Pending`, source not `Import`, and no job
    /// with the capture's key ([`capture_job_key`](crate::capture::capture_job_key))
    /// ever seen — a queued, finished or given-up job all mean the capture was
    /// tried or is being tried. Oldest first (`said_at`, then id); `limit`
    /// bounds the list, 0 means no limit, like every other port.
    async fn unprocessed_captures(&self, limit: u32) -> Result<Vec<Capture>, StoreError>;
    /// How many captures were **never processed**: the one rule
    /// [`unprocessed_captures`](Self::unprocessed_captures) shares, counted — the
    /// `/status` note's number, without reading the rows.
    async fn count_unprocessed_captures(&self) -> Result<u32, StoreError>;
    /// How many captures were said at or after `since` (by `said_at`, inclusive): the
    /// same rule [`recent_captures`](Self::recent_captures) filters by, counted — the
    /// `/status` 24-hour number, without reading the rows.
    async fn count_captures_since(&self, since: Timestamp) -> Result<u32, StoreError>;
    /// Raises the capture to `Sensitive` when it is `Normal`; `true` when it changed.
    /// Raise-only bookkeeping on text the user already wrote.
    async fn raise_capture_sensitivity(&self, id: CaptureId) -> Result<bool, StoreError>;
}
