//! Conversation turns: the `TurnRepo` implementation for the in-memory store.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, TurnId};
use letopis_core::item::Sensitivity;
use letopis_core::ports::TurnRepo;
use letopis_core::turn::Turn;

use crate::MemoryStore;

#[async_trait]
impl TurnRepo for MemoryStore {
    async fn add_turn(&self, turn: &Turn) -> Result<(), StoreError> {
        self.lock().turns.push(turn.clone());
        Ok(())
    }

    async fn add_turn_once(&self, turn: &Turn) -> Result<bool, StoreError> {
        let mut state = self.lock();
        if state.turns.iter().any(|t| t.id == turn.id) {
            return Ok(false);
        }
        state.turns.push(turn.clone());
        Ok(true)
    }

    async fn recent_turns(
        &self,
        channel: &str,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let mut out: Vec<Turn> = self
            .lock()
            .turns
            .iter()
            .filter(|t| t.channel == channel && t.at >= since)
            .cloned()
            .collect();
        out.sort_by_key(|t| t.at);
        if limit > 0 {
            let start = out.len().saturating_sub(limit as usize);
            out.drain(..start);
        }
        Ok(out)
    }

    /// The oldest `limit` turns strictly after `after`, oldest first, plus every
    /// further turn with the same `at` as the last of them; `limit` 0 gives
    /// nothing. Sorted by `(at, id)` like the Postgres store's `ORDER BY at, id`.
    async fn turns_after(
        &self,
        channel: &str,
        after: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut out: Vec<Turn> = self
            .lock()
            .turns
            .iter()
            .filter(|t| t.channel == channel && t.at > after)
            .cloned()
            .collect();
        out.sort_by_key(|t| (t.at, t.id));
        if out.len() > limit as usize {
            // Keep the tie at the cut whole: every turn up to the `limit`-th one's `at`.
            let last_at = out[limit as usize - 1].at;
            out.retain(|t| t.at <= last_at);
        }
        Ok(out)
    }

    async fn recent_turns_excluding(
        &self,
        exclude_prefixes: &[&str],
        exclude_exact: &[&str],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let mut out: Vec<Turn> = self
            .lock()
            .turns
            .iter()
            .filter(|t| {
                t.at >= since
                    && !exclude_exact.contains(&t.channel.as_str())
                    && !exclude_prefixes.iter().any(|p| t.channel.starts_with(p))
            })
            .cloned()
            .collect();
        out.sort_by_key(|t| t.at);
        if limit > 0 {
            let start = out.len().saturating_sub(limit as usize);
            out.drain(..start);
        }
        Ok(out)
    }

    async fn raise_turn_sensitivity(&self, capture: CaptureId) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let mut n = 0;
        for t in &mut state.turns {
            if t.capture == Some(capture) && t.sensitivity == Sensitivity::Normal {
                t.sensitivity = Sensitivity::Sensitive;
                n += 1;
            }
        }
        Ok(n)
    }

    async fn raise_turns_sensitivity(&self, ids: &[TurnId]) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let mut n = 0;
        for t in &mut state.turns {
            if ids.contains(&t.id) && t.sensitivity == Sensitivity::Normal {
                t.sensitivity = Sensitivity::Sensitive;
                n += 1;
            }
        }
        Ok(n)
    }

    /// The newest `limit` turns strictly before `before`, oldest first.
    async fn turns_before(
        &self,
        channel: &str,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        let mut out: Vec<Turn> = self
            .lock()
            .turns
            .iter()
            .filter(|t| t.channel == channel && t.at < before)
            .cloned()
            .collect();
        out.sort_by_key(|t| t.at);
        if limit > 0 {
            let start = out.len().saturating_sub(limit as usize);
            out.drain(..start);
        }
        Ok(out)
    }
}
