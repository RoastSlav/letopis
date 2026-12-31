//! The in-memory `mentions`: the record of items talked about or repeated,
//! behind the same mutex as the rest. Bookkeeping like the review state — never in the
//! change log, never undone.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::ports::{MentionRepo, MentionStat};

use super::MemoryStore;

/// One recorded mention, in recording order.
#[derive(Debug, Clone)]
pub(super) struct MentionRow {
    /// The item mentioned.
    pub(super) item: ItemId,
    /// The capture behind the mention, when there is one. Kept for parity with the
    /// `mentions` table (the Postgres store writes it); nothing reads it back yet, so
    /// the dead-code lint is allowed here on purpose.
    #[allow(
        dead_code,
        reason = "provenance kept for parity with the mentions table"
    )]
    pub(super) capture: Option<CaptureId>,
    /// When it was mentioned.
    pub(super) at: Timestamp,
}

#[async_trait]
impl MentionRepo for MemoryStore {
    /// Records one mention of `item` from `capture`, at `at`. An unknown item is
    /// `NotFound`, like the Postgres store's check.
    async fn add_mention(
        &self,
        item: ItemId,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        if !state.items.contains_key(&item) {
            return Err(StoreError::NotFound(format!("item {item}")));
        }
        state.mentions.push(MentionRow { item, capture, at });
        Ok(())
    }

    /// The mention stats of the items that have any, one row per item, in the order
    /// asked; items without a mention do not come back.
    async fn mention_stats(&self, items: &[ItemId]) -> Result<Vec<MentionStat>, StoreError> {
        let state = self.lock();
        let mut stats = Vec::new();
        for item in items {
            let mut count = 0u32;
            let mut latest: Option<Timestamp> = None;
            for row in &state.mentions {
                if &row.item == item {
                    count += 1;
                    latest = Some(match latest {
                        Some(at) => at.max(row.at),
                        None => row.at,
                    });
                }
            }
            if let Some(latest) = latest {
                stats.push(MentionStat {
                    item: *item,
                    count,
                    latest,
                });
            }
        }
        Ok(stats)
    }
}
