//! The passive-records port.

use crate::error::StoreError;
use crate::passive::{
    NewPassiveRecord, PassiveKind, PassiveQuery, PassiveRecord, PassiveStats, UpsertCounts,
};
use async_trait::async_trait;
use jiff::Timestamp;

/// Passive records: re-collectable copies of outside data — searchable, never
/// filed, never in the change log. Deletion is the user's explicit forgetting only:
/// there is no deletion by time, and nothing here is automatic.
#[async_trait]
pub trait PassiveRepo: Send + Sync {
    /// Stores a batch of records for `client`, keyed by (client, kind, key): rows not
    /// stored yet are inserted, rows whose title, location, text, `at` or meta differ are
    /// updated, identical rows are left alone. `at` stamps `created_at` and `updated_at`
    /// (rule R14). Duplicate (kind, key) within one batch is the caller's to refuse.
    async fn upsert_passive(
        &self,
        client: &str,
        records: &[NewPassiveRecord],
        at: Timestamp,
    ) -> Result<UpsertCounts, StoreError>;
    /// Records matching any query word — the title and the text, never the location/URL —
    /// more matched words first, ties newest `at` first; `kind`, `since`/`until` (on `at`,
    /// inclusive) and `limit` narrow.
    async fn search_passive(&self, query: &PassiveQuery) -> Result<Vec<PassiveRecord>, StoreError>;
    /// How many records of `client`, narrowed by kind and by an exact location.
    async fn count_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError>;
    /// Forgets the records of `client` matching the kind and exact location; how many
    /// went. The user's explicit `letopis passive forget` — the only way records
    /// leave the store.
    async fn delete_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError>;
    /// Forgets exactly the records of `client` whose `(kind, key)` is named; how many
    /// went. Unknown keys and the same key under another client are left alone. The
    /// owner's forget uses it to delete exactly the rows it saved.
    async fn delete_passive_keys(
        &self,
        client: &str,
        keys: &[(PassiveKind, String)],
    ) -> Result<u64, StoreError>;
    /// How much passive data there is: the total count and the client of the newest
    /// `updated_at` — the `/status` line.
    async fn passive_stats(&self) -> Result<PassiveStats, StoreError>;
}
