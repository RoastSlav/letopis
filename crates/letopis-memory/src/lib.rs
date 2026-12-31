//! The in-memory store: every store port behind one mutex.
//!
//! The golden-set runner (`letopis eval`, the hub's auto-run and `/eval`) needs a fresh
//! scratch store per golden case at runtime: cases run against one of these, seeded only with
//! what the case carries, so the real store is never touched. The store contract
//! runs against it too, through the testkit's re-export.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeRecord, RunKind};
use letopis_core::collection::Collection;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, CollectionId, ItemId, JobId, PreferenceId, RunId};
use letopis_core::item::{Item, Sensitivity};
use letopis_core::job::JobKind;
use letopis_core::ports::{LinkInfo, PreferenceRepo, VocabularyRepo};
use letopis_core::prefs::{Preference, VocabularyEntry};
use letopis_core::review::ReviewState;
use letopis_core::turn::Turn;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard};

mod api_clients;
mod app_chat;
mod attention;
mod calls;
mod captures;
mod changelog;
mod collections;
mod evidence;
mod golden;
mod jobs;
mod knowledge;
mod kv;
mod mentions;
mod pages;
mod passive;
mod plugins;
mod proposals;
mod read;
mod redo;
mod revert;
mod review;
mod search;
mod secrets;
mod settings;
mod turns;
mod undo;
mod web_auth;

/// Every store port, in memory, behind one mutex. Used by the tests and by the golden-set
/// runner (a scratch store per case).
#[derive(Debug, Default)]
pub struct MemoryStore {
    state: Mutex<State>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The recorded model calls, in recording order. Tests read them back — every web
    /// search is recorded like a model call, and the test wants to see it.
    pub fn model_calls(&self) -> Vec<letopis_core::model::ModelCall> {
        self.lock().model_calls.clone()
    }

    /// The state, recovering from a poisoned lock (a panic in one test must not wedge the rest).
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Everything the store holds. Plain collections; `apply` works on a clone so a failed set
/// writes nothing.
#[derive(Debug, Clone, Default)]
struct State {
    captures: Vec<Capture>,
    items: BTreeMap<ItemId, Item>,
    /// Links with a flag saying whether they were removed (kept so undo can revive them).
    links: Vec<(LinkInfo, bool)>,
    runs: Vec<RunRow>,
    log: Vec<ChangeRecord>,
    preferences: Vec<Preference>,
    vocabulary: Vec<VocabularyEntry>,
    /// API clients with their token hashes, in creation order.
    api_clients: Vec<(letopis_core::api_client::ApiClient, String)>,
    /// The API call log, in recording order.
    api_calls: Vec<letopis_core::api_client::ApiCall>,
    /// Passive records, in storage order: re-collectable copies of outside data,
    /// sensitive by default, deleted only by the user's explicit forget.
    passive: Vec<letopis_core::passive::PassiveRecord>,
    /// Settings sections, by name.
    settings: BTreeMap<String, serde_json::Value>,
    /// The settings change log, in recording order.
    settings_history: Vec<letopis_core::settings::SettingsChange>,
    /// Sealed secrets, by name.
    secrets: BTreeMap<String, letopis_core::settings::SealedSecret>,
    /// Plugin approvals, by plugin name.
    plugin_approvals: BTreeMap<String, letopis_core::ports::PluginApproval>,
    /// The web chat's conversation rows, in id order.
    app_messages: Vec<letopis_core::ports::AppMessage>,
    /// The web chat's change counter: every insert, edit and reaction change takes the next one,
    /// and every row takes that number as its `id` and its `seq`.
    app_seq: i64,
    /// The web chat's message keys: (channel, key) to the row's id, so a
    /// keyed send files its channel's key once.
    app_keys: BTreeMap<(String, String), i64>,
    /// The web login's credentials row; `None` before init.
    web_auth: Option<letopis_core::web_auth::WebCredentials>,
    /// The web login's recovery codes, by hash.
    web_recovery: web_auth::RecoveryHashes,
    /// The web login's sessions, by token hash.
    web_sessions: web_auth::SessionMap,
    turns: Vec<Turn>,
    jobs: Vec<JobRow>,
    /// The item's vector for an embedding model, with the item's `updated_at` when stored.
    embeddings: HashMap<(ItemId, String), (Vec<f32>, Timestamp)>,
    /// Review bookkeeping per item.
    reviews: HashMap<ItemId, ReviewState>,
    /// The recorded mentions, in recording order.
    mentions: Vec<mentions::MentionRow>,
    /// Collections: named sets of items, in creation order.
    collections: Vec<Collection>,
    /// Collection memberships in membership order: (collection, item).
    members: Vec<(CollectionId, ItemId)>,
    /// The small `kv` state: JSON values by key.
    kv: BTreeMap<String, serde_json::Value>,
    /// The recorded model calls, in recording order.
    model_calls: Vec<letopis_core::model::ModelCall>,
    /// Proposals, in creation order.
    proposals: Vec<letopis_core::proposal::Proposal>,
    /// Golden cases, in creation order.
    golden: Vec<letopis_core::golden::GoldenCase>,
    /// Standing pages, by id: Letopis's own derived views. Their changes travel
    /// through the change log like any other change.
    pages: BTreeMap<letopis_core::ids::PageId, letopis_core::pages::KnowledgePage>,
    /// The attention ledger: every card with answer buttons, in record order.
    asks: Vec<letopis_core::attention::Ask>,
}

impl State {
    /// Writes one item as it stands: the apply and the undo/redo writes all go through
    /// here (the hooks land here).
    fn write_item(&mut self, item: &Item) {
        self.items.insert(item.id, item.clone());
        // a `Sensitive` item holds no vectors — every model's, like the
        // Postgres store's `update_item_row`. A vector is derived data, not the
        // owner's, so the drop has no change-log row; an item lowered again is listed
        // by `needs_embedding` and the embed job recomputes it.
        if item.sensitivity == Sensitivity::Sensitive {
            self.embeddings.retain(|(id, _), _| *id != item.id);
        }
    }
}

/// A timestamp as the stores store it: truncated to microseconds. The database keeps
/// microseconds, so both stores return the same `updated_at` for the same undo time.
fn truncate(t: Timestamp) -> Result<Timestamp, StoreError> {
    Timestamp::from_nanosecond(i128::from(t.as_microsecond()) * 1_000)
        .map_err(|e| StoreError::Backend(format!("timestamp: {e}")))
}

/// One applied change set, for listing runs.
#[derive(Debug, Clone)]
struct RunRow {
    id: RunId,
    kind: RunKind,
    capture: Option<CaptureId>,
    /// The model role that produced the set, when it was a model run.
    role: Option<String>,
    /// The model id that produced the set, when known.
    model: Option<String>,
    at: Timestamp,
}

/// A queued job.
#[derive(Debug, Clone)]
struct JobRow {
    id: JobId,
    kind: JobKind,
    payload: serde_json::Value,
    run_at: Timestamp,
    /// When the job was queued: the run time it carried then (the Postgres store
    /// stores the same), kept apart from `run_at`, which a retry moves.
    created_at: Timestamp,
    unique_key: Option<String>,
    max_attempts: u32,
    attempt: u32,
    locked_until: Option<Timestamp>,
    finished: bool,
    /// The last failure's error text, kept for the overview's failed list.
    last_error: Option<String>,
    /// True once the job is given up (failed), not merely finished.
    failed: bool,
    /// When the job finished: `complete`'s time, or a given-up job's given `at` —
    /// the time `fail` was handed (what both stores store).
    finished_at: Option<Timestamp>,
}

#[async_trait]
impl PreferenceRepo for MemoryStore {
    async fn active_preferences(&self) -> Result<Vec<Preference>, StoreError> {
        let mut out: Vec<Preference> = self
            .lock()
            .preferences
            .iter()
            .filter(|p| p.active)
            .cloned()
            .collect();
        out.sort_by_key(|p| p.created_at);
        Ok(out)
    }

    async fn add_preference(
        &self,
        text: &str,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<Preference, StoreError> {
        let pref = Preference {
            id: PreferenceId::new(),
            text: text.to_string(),
            capture,
            created_at: at,
            active: true,
        };
        self.lock().preferences.push(pref.clone());
        Ok(pref)
    }

    async fn deactivate_preference(&self, id: PreferenceId) -> Result<(), StoreError> {
        let mut state = self.lock();
        let p = state
            .preferences
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("preference {id}")))?;
        p.active = false;
        Ok(())
    }
}

#[async_trait]
impl VocabularyRepo for MemoryStore {
    async fn vocabulary(&self) -> Result<Vec<VocabularyEntry>, StoreError> {
        Ok(self.lock().vocabulary.clone())
    }

    async fn add_vocabulary(
        &self,
        entry: &VocabularyEntry,
        _at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        match state
            .vocabulary
            .iter_mut()
            .find(|e| e.heard.eq_ignore_ascii_case(&entry.heard))
        {
            Some(existing) => existing.right = entry.right.clone(),
            None => state.vocabulary.push(entry.clone()),
        }
        Ok(())
    }

    async fn remove_vocabulary(&self, heard: &str) -> Result<bool, StoreError> {
        let mut state = self.lock();
        let before = state.vocabulary.len();
        state
            .vocabulary
            .retain(|e| e.heard.to_lowercase() != heard.to_lowercase());
        Ok(state.vocabulary.len() != before)
    }
}
