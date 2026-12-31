//! Passive records, in memory. Mirrors the Postgres store: the (client, kind, key)
//! key decides insert vs update vs unchanged, search words match the title and the text
//! (never the location/URL), and nothing is ever deleted by time. Search tokens split on
//! every non-alphanumeric character — the same split the generated `search` column applies
//! with `regexp_replace` — so hosts, file names and paths match by their parts in both
//! stores.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::item::Sensitivity;
use letopis_core::passive::{
    NewPassiveRecord, PassiveKind, PassiveQuery, PassiveRecord, PassiveStats, UpsertCounts,
    query_words,
};
use letopis_core::ports::PassiveRepo;
use letopis_core::search::search_words;
use std::collections::HashSet;
use uuid::Uuid;

use super::MemoryStore;

#[async_trait]
impl PassiveRepo for MemoryStore {
    /// The (client, kind, key) key decides: a row not stored yet is inserted, a row whose
    /// title, location, text, `at` or meta differs is updated, an identical row is left
    /// alone. Duplicate (kind, key) within one batch is the caller's to refuse.
    async fn upsert_passive(
        &self,
        client: &str,
        records: &[NewPassiveRecord],
        at: Timestamp,
    ) -> Result<UpsertCounts, StoreError> {
        let mut state = self.lock();
        let mut counts = UpsertCounts::default();
        for record in records {
            match state
                .passive
                .iter_mut()
                .find(|r| r.client == client && r.kind == record.kind && r.key == record.key)
            {
                None => {
                    state.passive.push(PassiveRecord {
                        id: Uuid::now_v7(),
                        client: client.to_string(),
                        kind: record.kind,
                        key: record.key.clone(),
                        title: record.title.clone(),
                        location: record.location.clone(),
                        text: record.text.clone(),
                        at: record.at,
                        sensitivity: Sensitivity::Sensitive,
                        meta: record.meta.clone(),
                        created_at: at,
                        updated_at: at,
                    });
                    counts.inserted += 1;
                }
                Some(existing) => {
                    let changed = existing.title != record.title
                        || existing.location != record.location
                        || existing.text != record.text
                        || existing.at != record.at
                        || existing.meta != record.meta;
                    if changed {
                        existing.title = record.title.clone();
                        existing.location = record.location.clone();
                        existing.text = record.text.clone();
                        existing.at = record.at;
                        existing.meta = record.meta.clone();
                        existing.updated_at = at;
                        counts.updated += 1;
                    } else {
                        counts.unchanged += 1;
                    }
                }
            }
        }
        Ok(counts)
    }

    /// Records matching any query word — the title and the text, never the location/URL —
    /// more matched words first, ties newest `at` first. The token filter splits every
    /// non-alphanumeric character as a boundary — the same split the generated `search`
    /// column applies with `regexp_replace` — so hosts and file names match by their parts
    /// in both stores; the match count is a lowercased substring check of the title and
    /// text, the same rule the Postgres store applies.
    async fn search_passive(&self, query: &PassiveQuery) -> Result<Vec<PassiveRecord>, StoreError> {
        let state = self.lock();
        let words = query_words(&query.words);
        let mut scored: Vec<(PassiveRecord, u32)> = Vec::new();
        for record in &state.passive {
            if let Some(kind) = query.kind
                && record.kind != kind
            {
                continue;
            }
            // The window on `at`, inclusive on both ends.
            let in_window = query.since.is_none_or(|since| record.at >= since)
                && query.until.is_none_or(|until| record.at <= until);
            if !in_window {
                continue;
            }
            let mut matched = 0;
            if !words.is_empty() {
                let mut tokens: HashSet<String> = search_words(&record.title).into_iter().collect();
                tokens.extend(search_words(&record.text));
                if !words.iter().any(|word| tokens.contains(word)) {
                    continue;
                }
                let title = record.title.to_lowercase();
                let text = record.text.to_lowercase();
                matched = words
                    .iter()
                    .filter(|word| title.contains(word.as_str()) || text.contains(word.as_str()))
                    .count() as u32;
            }
            scored.push((record.clone(), matched));
        }
        scored.sort_by(|(a, ma), (b, mb)| {
            mb.cmp(ma)
                .then_with(|| b.at.cmp(&a.at))
                .then_with(|| a.id.cmp(&b.id))
        });
        if query.limit > 0 {
            scored.truncate(query.limit as usize);
        }
        Ok(scored.into_iter().map(|(record, _)| record).collect())
    }

    /// How many records of `client`, narrowed by kind and by an exact location.
    async fn count_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        Ok(self
            .lock()
            .passive
            .iter()
            .filter(|r| {
                r.client == client
                    && kind.is_none_or(|k| r.kind == k)
                    && location.is_none_or(|loc| r.location == loc)
            })
            .count() as u64)
    }

    /// Forgets the records of `client` matching the kind and exact location; how many went.
    async fn delete_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let before = state.passive.len();
        state.passive.retain(|r| {
            !(r.client == client
                && kind.is_none_or(|k| r.kind == k)
                && location.is_none_or(|loc| r.location == loc))
        });
        Ok((before - state.passive.len()) as u64)
    }

    /// Forgets exactly the records of `client` whose `(kind, key)` is named; unknown
    /// keys and other clients' rows are left alone.
    async fn delete_passive_keys(
        &self,
        client: &str,
        keys: &[(PassiveKind, String)],
    ) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let before = state.passive.len();
        state.passive.retain(|r| {
            !(r.client == client
                && keys
                    .iter()
                    .any(|(kind, key)| r.kind == *kind && *key == r.key))
        });
        Ok((before - state.passive.len()) as u64)
    }

    /// The total count and the client of the newest `updated_at` (ties: the alphabetically
    /// first client, so every call reads the same).
    async fn passive_stats(&self) -> Result<PassiveStats, StoreError> {
        let state = self.lock();
        let count = state.passive.len() as u64;
        let newest = state.passive.iter().map(|r| r.updated_at).max();
        let last = newest.and_then(|at| {
            state
                .passive
                .iter()
                .filter(|r| r.updated_at == at)
                .min_by(|a, b| a.client.cmp(&b.client))
                .map(|r| (r.client.clone(), r.updated_at))
        });
        Ok(PassiveStats { count, last })
    }
}
