//! Search over items and their embeddings.

use async_trait::async_trait;
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::ports::{Search, SearchHit, SearchQuery};
use letopis_core::search::{rrf, search_words};

use super::{MemoryStore, State};

/// Cosine similarity of two vectors; 0 when they can't be compared.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

/// The item's newest stored vector of `dims` dimensions, by the stamp it was stored
/// under; an equal stamp picks either, as Postgres does. `None` when the item has no
/// vector of that dimension — then the item is not in the vector arm (the same
/// pick the Postgres store's `vector_rows` makes with its `DISTINCT ON`).
fn newest_vector(state: &State, item: ItemId, dims: usize) -> Option<&[f32]> {
    state
        .embeddings
        .iter()
        .filter(|((id, _), (vector, _))| *id == item && vector.len() == dims)
        .max_by_key(|(_, (_, at))| *at)
        .map(|(_, (vector, _))| vector.as_slice())
}

#[async_trait]
impl Search for MemoryStore {
    /// Items matching the query, best first; closed items stay out unless the query
    /// asks for them, like the Postgres store. The word matches and the vector
    /// similarities each form a ranked arm, capped at `limit` **before** the fusion;
    /// reciprocal rank fusion (k = 60) merges them by position and the fused list is
    /// cut to `limit`.
    async fn search_items(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, StoreError> {
        let state = self.lock();
        let query_words = search_words(&query.text);
        // The text arm: every item with a word match, best word score first.
        let mut text_arm: Vec<(ItemId, f32)> = Vec::new();
        // The vector arm: every item with a vector, best cosine first.
        let mut vector_arm: Vec<(ItemId, f32)> = Vec::new();
        for item in state.items.values() {
            // Closed items stay out unless asked for: the same rule as
            // `list_items` and the Postgres store's `CLOSED_STATUSES` filter.
            if !query.include_closed && !item.status.is_live() {
                continue;
            }
            if !query.kinds.is_empty() && !query.kinds.contains(&item.kind) {
                continue;
            }
            // The list filters, in the loop itself — before the arms are
            // capped, like the Postgres store's `push_filters`.
            if let Some(topic) = &query.topic
                && !item.topics.contains(topic)
            {
                continue;
            }
            if query.without_removed && item.status == ItemStatus::Removed {
                continue;
            }
            if query.normal_only && item.sensitivity != Sensitivity::Normal {
                continue;
            }
            // The date window: the item's newest **stated**
            // time — any capture said in the window — and the apply time only for items
            // with no captures at all. `since` inclusive, `until` exclusive — the same
            // bounds the Postgres store applies.
            if query.since.is_some() || query.until.is_some() {
                let in_window = |at| {
                    query.since.is_none_or(|since| at >= since)
                        && query.until.is_none_or(|until| at < until)
                };
                let stated_in_window = state
                    .captures
                    .iter()
                    .any(|cap| item.captures.contains(&cap.id) && in_window(cap.input.said_at));
                let matched = if item.captures.is_empty() {
                    in_window(item.updated_at)
                } else {
                    stated_in_window
                };
                if !matched {
                    continue;
                }
            }
            let title_words = search_words(&item.title);
            let body_words = search_words(&item.body);
            let mut score = 0.0;
            let mut matched = false;
            for word in &query_words {
                if title_words.contains(word) {
                    score += 2.0;
                    matched = true;
                } else if body_words.contains(word) {
                    score += 1.0;
                    matched = true;
                }
            }
            if matched {
                text_arm.push((item.id, score));
            }
            if let Some(qv) = &query.embedding {
                // The item ranks by its newest vector of the query's dimension; an item with only other-dimension vectors is not in the arm.
                if let Some(vector) = newest_vector(&state, item.id, qv.len()) {
                    vector_arm.push((item.id, cosine(qv, vector)));
                }
            }
        }
        // Rank each arm: best score first, ties by newest update then by id (stable).
        let updated = |id: &ItemId| state.items[id].updated_at;
        text_arm.sort_by(|(a, sa), (b, sb)| {
            sb.total_cmp(sa)
                .then_with(|| updated(b).cmp(&updated(a)))
                .then_with(|| b.cmp(a))
        });
        vector_arm.sort_by(|(a, sa), (b, sb)| {
            sb.total_cmp(sa)
                .then_with(|| updated(b).cmp(&updated(a)))
                .then_with(|| b.cmp(a))
        });
        // Cap each arm before the fusion, so one arm can't crowd out the others.
        let cap = if query.limit > 0 {
            query.limit as usize
        } else {
            usize::MAX
        };
        text_arm.truncate(cap);
        vector_arm.truncate(cap);
        let arms = [
            text_arm.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
            vector_arm.into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        ];
        let mut hits: Vec<SearchHit> = rrf(&arms)
            .into_iter()
            .map(|(item, score)| SearchHit { item, score })
            .collect();
        if query.limit > 0 {
            hits.truncate(query.limit as usize);
        }
        Ok(hits)
    }

    async fn similar_items(
        &self,
        embedding: &[f32],
        min_similarity: f32,
        limit: u32,
    ) -> Result<Vec<(ItemId, f32)>, StoreError> {
        let state = self.lock();
        let mut found: Vec<(ItemId, f32)> = Vec::new();
        for item in state.items.values().filter(|item| item.status.is_live()) {
            // The newest vector of the query's dimension (an equal stamp: either).
            if let Some(vector) = newest_vector(&state, item.id, embedding.len()) {
                let similarity = cosine(embedding, vector);
                if similarity >= min_similarity {
                    found.push((item.id, similarity));
                }
            }
        }
        // Best first; ties by the item's last update, then id, both descending —
        // the order the search arms use, in both stores alike.
        found.sort_by(|(a, sa), (b, sb)| {
            sb.total_cmp(sa)
                .then_with(|| state.items[b].updated_at.cmp(&state.items[a].updated_at))
                .then_with(|| b.cmp(a))
        });
        if limit > 0 {
            found.truncate(limit as usize);
        }
        Ok(found)
    }

    async fn set_embedding(
        &self,
        item: ItemId,
        model: &str,
        text: &str,
        vector: &[f32],
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let current = state
            .items
            .get(&item)
            .ok_or_else(|| StoreError::NotFound(format!("item {item}")))?;
        // a `Sensitive` item takes no vector — the embed job may race
        // a raise, so the item's own sensitivity decides.
        if current.sensitivity != Sensitivity::Normal {
            return Ok(());
        }
        // a vector of text the item no longer has is not stored — the embed
        // job read its text before an edit landed; the item stays listed.
        if format!("{}\n{}", current.title, current.body) != text {
            return Ok(());
        }
        let updated_at = current.updated_at;
        state
            .embeddings
            .insert((item, model.to_string()), (vector.to_vec(), updated_at));
        Ok(())
    }

    async fn needs_embedding(
        &self,
        model: &str,
        limit: u32,
    ) -> Result<Vec<(ItemId, String)>, StoreError> {
        let state = self.lock();
        let mut stale: Vec<&Item> = state
            .items
            .values()
            .filter(|item| item.status.is_live())
            // Sensitive text never reaches the embeddings endpoint.
            .filter(|item| item.sensitivity == Sensitivity::Normal)
            .filter(
                |item| match state.embeddings.get(&(item.id, model.to_string())) {
                    None => true,
                    Some((_, at)) => *at < item.updated_at,
                },
            )
            .collect();
        stale.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        if limit > 0 {
            stale.truncate(limit as usize);
        }
        Ok(stale
            .iter()
            .map(|item| (item.id, format!("{}\n{}", item.title, item.body)))
            .collect())
    }
}
