//! The `/status` facts as data: what `/status` shows, in one struct. The chat
//! command renders a [`StatusView`] to text (the engine's `render`); the web page reads the
//! same view without parsing it.

use crate::change::RunSummary;
use crate::job::JobsOverview;
use crate::model::ProviderStatus;
use crate::ports::CallSpend;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// The passive records of the collectors, for `/status`: how many and from whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassiveLast {
    /// How many passive records exist.
    pub count: u64,
    /// The client of the record with the newest `updated_at`.
    pub client: String,
    /// When that record was updated.
    pub at: Timestamp,
}

/// What `/status` knows, read from the store ports at one moment: the engine fills it
/// ([`letopis_engine::status::StatusReader`]) and the renderers show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusView {
    /// When the view was read.
    pub at: Timestamp,
    /// Every configured provider's state.
    pub providers: Vec<ProviderStatus>,
    /// Captures saved in the last 24 h.
    pub captures_24h: u32,
    /// Live (not removed) items.
    pub live_items: u32,
    /// The passive records, when there are any.
    pub passive: Option<PassiveLast>,
    /// This month's cloud spend and the calls nothing could price.
    pub spend: CallSpend,
    /// The five newest runs, newest first.
    pub recent_runs: Vec<RunSummary>,
    /// The job queue overview: queued, running, and done and failed from the last
    /// 24 h on.
    pub jobs: JobsOverview,
    /// Messages saved but never processed, counted at the read:
    /// the field the renderers show, so `notes` keep only what sources add.
    pub unprocessed: u32,
    /// The lines the registered `StatusSource`s add (plain text, in their order).
    pub notes: Vec<String>,
}
