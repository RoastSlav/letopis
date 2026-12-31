//! Reading items and their links.

use async_trait::async_trait;
use letopis_core::collection::Collection;
use letopis_core::error::StoreError;
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::{Item, ItemStatus, Sensitivity, Topic};
use letopis_core::ports::{ItemQuery, ItemRead, LinkInfo};
use std::collections::BTreeMap;

use super::MemoryStore;

#[async_trait]
impl ItemRead for MemoryStore {
    async fn item(&self, id: ItemId) -> Result<Option<Item>, StoreError> {
        Ok(self.lock().items.get(&id).cloned())
    }

    async fn items_by_id(&self, ids: &[ItemId]) -> Result<Vec<Item>, StoreError> {
        let state = self.lock();
        Ok(ids
            .iter()
            .filter_map(|id| state.items.get(id).cloned())
            .collect())
    }

    async fn list_items(&self, query: &ItemQuery) -> Result<Vec<Item>, StoreError> {
        let state = self.lock();
        let mut out: Vec<Item> = state
            .items
            .values()
            .filter(|item| {
                if !query.kinds.is_empty() && !query.kinds.contains(&item.kind) {
                    return false;
                }
                if let Some(project) = query.project
                    && item.project != Some(project)
                {
                    return false;
                }
                if let Some(person) = query.person
                    && item.person != Some(person)
                {
                    return false;
                }
                // Items for any of these people (OR
                // across them), like the Postgres store's.
                if !query.persons.is_empty()
                    && !item
                        .person
                        .is_some_and(|person| query.persons.contains(&person))
                {
                    return false;
                }
                // The waiting-on scope — items waiting on exactly this condition
                // (trimmed compare, like the Postgres store's).
                if let Some(waiting) = &query.waiting_on
                    && item.waiting_on.as_deref() != Some(waiting.trim())
                {
                    return false;
                }
                // Only items that wait on something
                // (trimmed, like the Postgres store's).
                if query.has_waiting_on
                    && !item
                        .waiting_on
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                {
                    return false;
                }
                if let Some(capture) = query.capture
                    && !item.captures.contains(&capture)
                {
                    return false;
                }
                if let Some(topic) = &query.topic
                    && !item.topics.contains(topic)
                {
                    return false;
                }
                if !query.topics.is_empty()
                    && !query.topics.iter().any(|topic| item.topics.contains(topic))
                {
                    return false;
                }
                if query.awake_only && item.dormant {
                    return false;
                }
                if !query.include_closed && !item.status.is_live() {
                    return false;
                }
                // The removed ones are left out here, before the limit, so they cannot
                // fill a read and hide the older items behind them.
                if query.without_removed && item.status == ItemStatus::Removed {
                    return false;
                }
                // Only items with this sensitivity, in the read itself,
                // before the limit.
                if let Some(sensitivity) = query.sensitivity
                    && item.sensitivity != sensitivity
                {
                    return false;
                }
                if let Some(since) = query.updated_since
                    && item.updated_at < since
                {
                    return false;
                }
                if let Some(before) = query.updated_before
                    && item.updated_at >= before
                {
                    return false;
                }
                if let Some(before) = query.stale_or_dormant_before
                    && !item.dormant
                    && item.updated_at >= before
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        if query.offset > 0 {
            out.drain(..query.offset.min(out.len() as u32) as usize);
        }
        if query.limit > 0 {
            out.truncate(query.limit as usize);
        }
        Ok(out)
    }

    /// The bodies of items in any status whose body contains `needle` — a plain
    /// substring compare, `%` and `_` are not patterns — in id order (the map's).
    async fn bodies_containing(&self, needle: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .lock()
            .items
            .values()
            .filter(|item| item.body.contains(needle))
            .map(|item| item.body.clone())
            .collect())
    }

    /// How many live items: the one rule the default [`list_items`](Self::list_items)
    /// keeps — `is_live`, dormant ones included — counted.
    async fn count_live_items(&self) -> Result<u32, StoreError> {
        Ok(self
            .lock()
            .items
            .values()
            .filter(|item| item.status.is_live())
            .count() as u32)
    }

    async fn topics(&self) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.topic_counts(true)
    }

    async fn topics_visible(
        &self,
        include_sensitive: bool,
    ) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.topic_counts(include_sensitive)
    }

    async fn waiting_on_values(&self, limit: u32) -> Result<Vec<(String, u32)>, StoreError> {
        let state = self.lock();
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        for item in state.items.values() {
            if !item.status.is_live() {
                continue;
            }
            if let Some(value) = item.waiting_on.as_deref().map(str::trim)
                && !value.is_empty()
            {
                *counts.entry(value.to_string()).or_default() += 1;
            }
        }
        let mut out: Vec<(String, u32)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit as usize);
        Ok(out)
    }

    async fn links(&self, item: ItemId) -> Result<Vec<LinkInfo>, StoreError> {
        let state = self.lock();
        Ok(state
            .links
            .iter()
            .filter(|(info, removed)| !*removed && (info.from == item || info.to == item))
            .map(|(info, _)| *info)
            .collect())
    }

    /// Every current link with either end in `items`, each once, in the order
    /// [`links`](Self::links) uses. Mirrors the Postgres query: the link rows
    /// themselves, so a link between two asked items comes back once.
    async fn links_of(&self, items: &[ItemId]) -> Result<Vec<LinkInfo>, StoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let state = self.lock();
        Ok(state
            .links
            .iter()
            .filter(|(info, removed)| {
                !*removed && (items.contains(&info.from) || items.contains(&info.to))
            })
            .map(|(info, _)| *info)
            .collect())
    }

    async fn collections(&self) -> Result<Vec<(Collection, u32)>, StoreError> {
        let state = self.lock();
        let mut counts: BTreeMap<CollectionId, u32> = BTreeMap::new();
        for (collection, item) in &state.members {
            // Only live members count: a removed item is no longer "in" the collection.
            let live = state
                .items
                .get(item)
                .is_none_or(|item| item.status != letopis_core::item::ItemStatus::Removed);
            if live {
                *counts.entry(*collection).or_default() += 1;
            }
        }
        let mut out: Vec<(Collection, u32)> = state
            .collections
            .iter()
            .map(|c| (c.clone(), counts.get(&c.id).copied().unwrap_or(0)))
            .collect();
        out.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.name.cmp(&b.0.name))
                .then_with(|| a.0.id.cmp(&b.0.id))
        });
        Ok(out)
    }

    async fn collection_items(&self, id: CollectionId) -> Result<Vec<ItemId>, StoreError> {
        Ok(self
            .lock()
            .members
            .iter()
            .filter(|(collection, _)| *collection == id)
            .map(|(_, item)| *item)
            .collect())
    }

    async fn collections_of(&self, item: ItemId) -> Result<Vec<Collection>, StoreError> {
        let state = self.lock();
        // A removed item is no longer "in" any collection, like Postgres.
        let live = state
            .items
            .get(&item)
            .is_none_or(|item| item.status != letopis_core::item::ItemStatus::Removed);
        if !live {
            return Ok(Vec::new());
        }
        let mut out: Vec<Collection> = state
            .members
            .iter()
            .filter(|(_, member)| *member == item)
            .filter_map(|(collection, _)| {
                state
                    .collections
                    .iter()
                    .find(|c| c.id == *collection)
                    .cloned()
            })
            .collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }
}

impl MemoryStore {
    /// The topic counts both [`ItemRead::topics`] and [`ItemRead::topics_visible`] read:
    /// live items, most used first, then by name. With `include_sensitive` false only
    /// normal items count: a topic only sensitive items carry is absent, shared topics
    /// count the normal ones.
    fn topic_counts(&self, include_sensitive: bool) -> Result<Vec<(Topic, u32)>, StoreError> {
        let state = self.lock();
        let mut counts: BTreeMap<Topic, u32> = BTreeMap::new();
        for item in state.items.values() {
            if !item.status.is_live() {
                continue;
            }
            if !include_sensitive && item.sensitivity != Sensitivity::Normal {
                continue;
            }
            for topic in &item.topics {
                *counts.entry(topic.clone()).or_default() += 1;
            }
        }
        let mut out: Vec<(Topic, u32)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }
}
