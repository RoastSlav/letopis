//! Jobs for the queue.

use crate::ids::JobId;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;

/// A job kind: a short name with a typed payload. Plugins will add kinds later.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobKind(pub String);

impl JobKind {
    /// Process a new capture: enrich, file, answer. Payload: [`CapturePayload`].
    pub fn process_capture() -> Self {
        Self("process_capture".into())
    }
    /// Run the check step on a filing. Payload: [`CapturePayload`].
    pub fn check_capture() -> Self {
        Self("check_capture".into())
    }
    /// Describe the images of one capture whose descriptions failed during
    /// enrichment. Payload: [`CapturePayload`] with `source: None`; the
    /// unique key is `describe:<capture id>`, so at most one waits per capture.
    /// The retry reads the capture when it runs, so an image that got its note
    /// meanwhile is not described twice.
    pub fn describe_images() -> Self {
        Self("describe_images".into())
    }
    /// Compute missing embeddings. Payload: `{}`.
    pub fn embed() -> Self {
        Self("embed".into())
    }
    /// Regenerate the vault. Payload: `{}`.
    pub fn export_vault() -> Self {
        Self("export_vault".into())
    }
    /// The nightly tidy pass. Payload: `{}`. Tidy runs as the first module
    /// of the dream job, which the scheduler enqueues; the kind stays for jobs already
    /// queued when the change lands.
    pub fn tidy() -> Self {
        Self("tidy".into())
    }
    /// The nightly dreaming run: the wake gate and the dream modules.
    /// Payload: `{}`; the unique key is `dream:<date>`.
    pub fn dream() -> Self {
        Self("dream".into())
    }
    /// The morning message. Payload: `{}`.
    pub fn morning() -> Self {
        Self("morning".into())
    }
    /// The evening review. Payload: `{}`.
    pub fn evening_review() -> Self {
        Self("evening_review".into())
    }
    /// The daily LiteLLM price-list refresh: fetch the public price list and
    /// store the parsed table in `kv`. Payload: `{}`; the unique key is
    /// `pricing_refresh:<date>`.
    pub fn pricing_refresh() -> Self {
        Self("pricing_refresh".into())
    }
    /// Offer the open proposals as Discord cards: up to 3 to the user's
    /// home channel. Payload: `{}`.
    pub fn proposals() -> Self {
        Self("proposals".into())
    }
    /// Send one proposal card: the card for a single proposal, as its own job,
    /// so a failed card retries alone and never resends the morning message or the
    /// other cards. Payload: `{"proposal": "<uuid>"}`; the unique key
    /// is `proposal-card:<id>:<offer>` — the proposal's `created_at` for a first offer,
    /// the deferral's `decided_at` for a re-offer after "Not now" — so a card goes out
    /// once per offer, never every morning.
    pub fn proposal_card() -> Self {
        Self("proposal_card".into())
    }
    /// The golden-set run: queued by the hub at start when the quick-pass
    /// config changed and by `/eval` on demand. Payload `{}`; the manual jobs share
    /// the unique key `eval:manual`, so one runs at a time.
    pub fn eval() -> Self {
        Self("eval".into())
    }

    /// File an assistant session's unfiled owner messages. Payload
    /// `{"channel": "<api:client:session>"}`; the unique key is `session:<channel>` (after
    /// the idle time) or `session-end:<channel>` (when the app says the session ended).
    pub fn file_session() -> Self {
        Self("file_session".into())
    }

    /// One run of a plugin's manifest job. Payload `{"plugin", "job", "slot_start"}`;
    /// the unique key is `plugin:<name>:<job>:<slot>`.
    pub fn plugin_job() -> Self {
        Self("plugin_job".into())
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The error a job whose last attempt died is given up with: a crash
/// mid-run leaves it locked with `attempts = max_attempts`, a claim never takes it
/// again and nothing reports it — once its lease has ended, `claim` marks it given
/// up with this error, in the state and columns a normal give-up uses, so it appears
/// among the failed jobs. Both stores use it; the contract test names the text.
pub const LAST_ATTEMPT_DIED: &str = "the last attempt did not finish";

/// Payload for jobs about one capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturePayload {
    /// The capture.
    pub capture: crate::ids::CaptureId,
    /// The source message on the chat platform, when the capture came from chat
    /// (the Discord intake passes it): the job settles the reaction on it when it
    /// finishes. `None` for CLI and import captures, and for payloads written
    /// before this field existed.
    #[serde(default)]
    pub source: Option<crate::chat::MessageRef>,
}

/// A job to enqueue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewJob {
    /// Its kind.
    pub kind: JobKind,
    /// JSON payload for the kind.
    pub payload: serde_json::Value,
    /// Not before this time.
    pub run_at: Timestamp,
    /// When set, a second job with the same key is not enqueued while the first exists
    /// (e.g. `morning:2026-12-09`).
    pub unique_key: Option<String>,
    /// How many attempts before it is given up.
    pub max_attempts: u32,
}

/// A claimed job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// Its id.
    pub id: JobId,
    /// Its kind.
    pub kind: JobKind,
    /// JSON payload.
    pub payload: serde_json::Value,
    /// Attempts so far, including this one.
    pub attempt: u32,
    /// Its limit.
    pub max_attempts: u32,
    /// Its unique key, when it was enqueued with one (e.g. `morning:2026-12-09`): the
    /// handler that runs it can tell which day it belongs to, even a retry after midnight.
    /// `None` for jobs without a key; defaults to `None` when deserializing an
    /// older job.
    #[serde(default)]
    pub unique_key: Option<String>,
}

/// One kind's queue counts for the overview: what waits, what runs, and what
/// finished from `since` on (a failure from last month does not shout forever).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCount {
    /// The kind this row counts.
    pub kind: JobKind,
    /// Waiting and backing-off jobs: state `queued`, not locked.
    pub queued: u32,
    /// Claimed jobs: locked past `now`.
    pub running: u32,
    /// Jobs completed at or after `since`.
    pub done: u32,
    /// Jobs given up at or after `since`.
    pub failed: u32,
}

/// One given-up job in the overview's failed list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedJob {
    /// The job's id.
    pub id: JobId,
    /// Its kind.
    pub kind: JobKind,
    /// Its last error, cut to 500 characters (empty when there is none).
    pub error: String,
    /// Attempts used.
    pub attempts: u32,
    /// Its attempt limit.
    pub max_attempts: u32,
    /// When it finished: the queue's `finished_at` — a given-up job's finish is the
    /// time `fail` was given, the instant the failure was observed.
    pub at: Timestamp,
}

/// The queue overview: one count row per kind that has anything to say, and
/// the newest failed jobs, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobsOverview {
    /// One row per kind with any non-zero count, sorted by kind name.
    pub counts: Vec<JobCount>,
    /// The newest `failed_limit` failed jobs finished at or after `since`,
    /// newest first (ties by id).
    pub failed: Vec<FailedJob>,
}

impl JobsOverview {
    /// The sum of `f` over every count row: the overview's total for one facet.
    pub fn total(&self, f: impl Fn(&JobCount) -> u32) -> u32 {
        self.counts.iter().map(f).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::MessageRef;

    /// A payload written before the `source` field existed still deserializes:
    /// the field defaults to `None`, so old queued jobs keep working.
    #[test]
    fn a_capture_payload_without_source_still_parses() {
        let id = crate::ids::CaptureId::new();
        let payload: CapturePayload =
            serde_json::from_str(&format!(r#"{{"capture": "{id}"}}"#)).unwrap();
        assert_eq!(payload.capture, id);
        assert_eq!(payload.source, None);
    }

    /// The source message round-trips through the payload: the job reads it back
    /// to settle the reaction on the user's message.
    #[test]
    fn the_source_message_round_trips_through_the_payload() {
        let id = crate::ids::CaptureId::new();
        let source = MessageRef {
            channel: crate::chat::ChannelRef("5001".to_string()),
            id: "1001".to_string(),
        };
        let payload = CapturePayload {
            capture: id,
            source: Some(source.clone()),
        };
        let json = serde_json::to_value(&payload).unwrap();
        let back: CapturePayload = serde_json::from_value(json).unwrap();
        assert_eq!(back.source, Some(source));
    }
}
