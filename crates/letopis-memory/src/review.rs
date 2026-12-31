//! Review state.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::ports::ReviewRepo;
use letopis_core::review::ReviewState;

use super::{MemoryStore, State};

/// The Postgres store enforces the foreign key to `items`; the memory store does the same
/// check by hand, so both stores fail the same way on an unknown item.
fn require_item(state: &State, item: ItemId) -> Result<(), StoreError> {
    if state.items.contains_key(&item) {
        Ok(())
    } else {
        Err(StoreError::NotFound(format!("item {item}")))
    }
}

#[async_trait]
impl ReviewRepo for MemoryStore {
    /// The state of each item, in the order asked; items with no row yet get the default.
    async fn review_states(&self, items: &[ItemId]) -> Result<Vec<ReviewState>, StoreError> {
        let state = self.lock();
        Ok(items
            .iter()
            .map(|id| {
                state
                    .reviews
                    .get(id)
                    .copied()
                    .unwrap_or_else(|| ReviewState::new(*id))
            })
            .collect())
    }

    /// Counts one more showing for each item — a repeated id counts once — and stamps
    /// `last_shown`.
    async fn mark_shown(&self, items: &[ItemId], at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        for id in dedup(items) {
            require_item(&state, id)?;
            let row = state
                .reviews
                .entry(id)
                .or_insert_with(|| ReviewState::new(id));
            row.shown = row.shown.saturating_add(1);
            row.last_shown = Some(at);
        }
        Ok(())
    }

    /// Counts one more skip and returns the new count.
    async fn mark_skipped(&self, item: ItemId, _at: Timestamp) -> Result<u32, StoreError> {
        let mut state = self.lock();
        require_item(&state, item)?;
        let row = state
            .reviews
            .entry(item)
            .or_insert_with(|| ReviewState::new(item));
        row.skips = row.skips.saturating_add(1);
        Ok(row.skips)
    }

    /// Forgets the skip count.
    async fn reset_skips(&self, item: ItemId, _at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        require_item(&state, item)?;
        if let Some(row) = state.reviews.get_mut(&item) {
            row.skips = 0;
        }
        Ok(())
    }

    /// Hides the item from reviews until `until`. The memory store keeps no `updated_at`
    /// on review rows, so `at` is accepted like the other writes and not stored.
    async fn snooze(
        &self,
        item: ItemId,
        until: Timestamp,
        _at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        require_item(&state, item)?;
        let row = state
            .reviews
            .entry(item)
            .or_insert_with(|| ReviewState::new(item));
        row.snoozed_until = Some(until);
        Ok(())
    }

    /// Sets or clears the background flag.
    async fn set_background(
        &self,
        item: ItemId,
        on: bool,
        _at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        require_item(&state, item)?;
        let row = state
            .reviews
            .entry(item)
            .or_insert_with(|| ReviewState::new(item));
        row.background = on;
        Ok(())
    }

    /// Stamps `nudged_at`: the item was mentioned once in a receipt.
    async fn mark_nudged(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        require_item(&state, item)?;
        let row = state
            .reviews
            .entry(item)
            .or_insert_with(|| ReviewState::new(item));
        row.nudged_at = Some(at);
        Ok(())
    }
}

/// The ids without repeats, in the order first seen (Postgres refuses to affect the same row
/// twice in one upsert; the memory store keeps the same semantics).
fn dedup(items: &[ItemId]) -> Vec<ItemId> {
    let mut out: Vec<ItemId> = Vec::with_capacity(items.len());
    for id in items {
        if !out.contains(id) {
            out.push(*id);
        }
    }
    out
}
