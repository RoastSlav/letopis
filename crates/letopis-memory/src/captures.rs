//! The capture port (`CaptureRepo`), in memory: every method under one lock hold.
//! The one-write [`save_capture_queued`](CaptureRepo::save_capture_queued)
//! saves the capture, its source-turns note and its `process_capture` job
//! together, so a crash between the three can never leave a `Pending` capture
//! that no job will process.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::capture::{
    Capture, CaptureSource, CaptureStatus, Enrichment, ImageNote, NewCapture, capture_job_key,
    source_turns_key,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, JobId};
use letopis_core::item::Sensitivity;
use letopis_core::job::{CapturePayload, JobKind};
use letopis_core::ports::{CaptureJob, CaptureRepo};
use std::cmp::Reverse;

use super::{JobRow, MemoryStore};

#[async_trait]
impl CaptureRepo for MemoryStore {
    async fn save_capture(
        &self,
        capture: NewCapture,
        at: Timestamp,
    ) -> Result<Capture, StoreError> {
        let saved = Capture {
            id: CaptureId::new(),
            input: capture,
            enrichment: Enrichment::default(),
            status: CaptureStatus::Pending,
            error: None,
            saved_at: at,
            processed_at: None,
        };
        self.lock().captures.push(saved.clone());
        Ok(saved)
    }

    /// Saves the capture, its source-turns note and its job under one lock hold.
    /// A `max_attempts` of zero is refused before anything is written — the check
    /// the `jobs` table's `CHECK (max_attempts > 0)` enforces in Postgres, where
    /// the job goes in last, so a refusal rolls the whole write back.
    async fn save_capture_queued(
        &self,
        capture: NewCapture,
        at: Timestamp,
        job: CaptureJob,
    ) -> Result<Capture, StoreError> {
        if job.max_attempts == 0 {
            return Err(StoreError::Backend(
                "max_attempts must be greater than zero".into(),
            ));
        }
        let saved = Capture {
            id: CaptureId::new(),
            input: capture,
            enrichment: Enrichment::default(),
            status: CaptureStatus::Pending,
            error: None,
            saved_at: at,
            processed_at: None,
        };
        let payload = serde_json::to_value(CapturePayload {
            capture: saved.id,
            source: job.source,
        })
        .map_err(|e| StoreError::Backend(format!("payload: {e}")))?;
        let mut state = self.lock();
        if let Some(turns) = &job.source_turns {
            state.kv.insert(source_turns_key(saved.id), turns.clone());
        }
        state.jobs.push(JobRow {
            id: JobId::new(),
            kind: JobKind::process_capture(),
            payload,
            run_at: job.run_at,
            created_at: job.run_at,
            unique_key: Some(capture_job_key(saved.id)),
            max_attempts: job.max_attempts,
            attempt: 0,
            locked_until: None,
            finished: false,
            last_error: None,
            failed: false,
            finished_at: None,
        });
        state.captures.push(saved.clone());
        Ok(saved)
    }

    async fn capture(&self, id: CaptureId) -> Result<Option<Capture>, StoreError> {
        Ok(self.lock().captures.iter().find(|c| c.id == id).cloned())
    }

    /// In the order asked, skipping unknown ids — one pass over the store,
    /// not one lock-and-search per id.
    async fn captures_by_ids(&self, ids: &[CaptureId]) -> Result<Vec<Capture>, StoreError> {
        let state = self.lock();
        Ok(ids
            .iter()
            .filter_map(|id| state.captures.iter().find(|c| &c.id == id).cloned())
            .collect())
    }

    /// Stores what enrichment found, replacing earlier enrichment; status, error and
    /// `processed_at` stay as they are.
    async fn set_enrichment(&self, id: CaptureId, e: &Enrichment) -> Result<(), StoreError> {
        let mut state = self.lock();
        let c = state
            .captures
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("capture {id}")))?;
        c.enrichment = e.clone();
        Ok(())
    }

    /// Appends the note, replacing one with the same `sha256`; status, error and
    /// `processed_at` stay as they are. Unknown id → NotFound.
    async fn add_image_note(&self, id: CaptureId, note: &ImageNote) -> Result<(), StoreError> {
        let mut state = self.lock();
        let c = state
            .captures
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("capture {id}")))?;
        c.enrichment
            .images
            .retain(|existing| existing.sha256 != note.sha256);
        c.enrichment.images.push(note.clone());
        Ok(())
    }

    async fn set_capture_status(
        &self,
        id: CaptureId,
        status: CaptureStatus,
        error: Option<String>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let c = state
            .captures
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("capture {id}")))?;
        c.status = status;
        c.error = error;
        c.processed_at = Some(at);
        Ok(())
    }

    async fn raise_capture_sensitivity(&self, id: CaptureId) -> Result<bool, StoreError> {
        let mut state = self.lock();
        match state.captures.iter_mut().find(|c| c.id == id) {
            Some(c) if c.input.sensitivity == Sensitivity::Normal => {
                c.input.sensitivity = Sensitivity::Sensitive;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn recent_captures(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        let mut out: Vec<Capture> = self
            .lock()
            .captures
            .iter()
            .filter(|c| c.input.said_at >= since)
            .cloned()
            .collect();
        out.sort_by_key(|c| Reverse(c.input.said_at));
        if limit > 0 {
            out.truncate(limit as usize);
        }
        Ok(out)
    }

    /// The `(id, imported_from)` of every capture whose `imported_from` starts with
    /// `prefix`, newest said first (`said_at`, then id, descending). `starts_with` is a
    /// plain text compare: `%` and `_` are not patterns.
    async fn imported_captures(
        &self,
        prefix: &str,
    ) -> Result<Vec<(CaptureId, String)>, StoreError> {
        let mut found: Vec<Capture> = self
            .lock()
            .captures
            .iter()
            .filter(|c| {
                c.input
                    .imported_from
                    .as_deref()
                    .is_some_and(|from| from.starts_with(prefix))
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| (&b.input.said_at, &b.id).cmp(&(&a.input.said_at, &a.id)));
        Ok(found
            .into_iter()
            .map(|c| (c.id, c.input.imported_from.unwrap_or_default()))
            .collect())
    }

    async fn captures_saved_since(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        let mut out: Vec<Capture> = self
            .lock()
            .captures
            .iter()
            .filter(|c| c.saved_at >= since)
            .cloned()
            .collect();
        out.sort_by_key(|c| Reverse(c.saved_at));
        if limit > 0 {
            out.truncate(limit as usize);
        }
        Ok(out)
    }

    /// The captures never processed: pending, not imported, and no job
    /// with their key in any state — [`is_unprocessed`], the one predicate
    /// [`count_unprocessed_captures`](Self::count_unprocessed_captures) shares, so a
    /// capture whose job gave up is not left behind. Oldest first; `limit` bounds the
    /// list, 0 means no limit, under one lock hold.
    async fn unprocessed_captures(&self, limit: u32) -> Result<Vec<Capture>, StoreError> {
        let state = self.lock();
        let mut out: Vec<Capture> = state
            .captures
            .iter()
            .filter(|c| is_unprocessed(&state, c))
            .cloned()
            .collect();
        out.sort_by(|a, b| (&a.input.said_at, &a.id).cmp(&(&b.input.said_at, &b.id)));
        if limit > 0 {
            out.truncate(limit as usize);
        }
        Ok(out)
    }

    /// The captures never processed, counted: [`is_unprocessed`], the one
    /// predicate [`unprocessed_captures`](Self::unprocessed_captures) shares.
    async fn count_unprocessed_captures(&self) -> Result<u32, StoreError> {
        let state = self.lock();
        Ok(state
            .captures
            .iter()
            .filter(|c| is_unprocessed(&state, c))
            .count() as u32)
    }

    /// How many captures were said at or after `since` (by `said_at`, inclusive): the
    /// one predicate [`recent_captures`](Self::recent_captures) filters by, counted.
    async fn count_captures_since(&self, since: Timestamp) -> Result<u32, StoreError> {
        Ok(self
            .lock()
            .captures
            .iter()
            .filter(|c| c.input.said_at >= since)
            .count() as u32)
    }
}

/// The "never processed" rule, one predicate both the list and the count use
/// so they cannot drift: pending, not imported, and no job with their key in any state
/// — queued, done or given up — so a capture whose job gave up is not left behind.
fn is_unprocessed(state: &super::State, c: &Capture) -> bool {
    c.status == CaptureStatus::Pending
        && c.input.source != CaptureSource::Import
        && !state
            .jobs
            .iter()
            .any(|j| j.unique_key.as_deref() == Some(capture_job_key(c.id).as_str()))
}
