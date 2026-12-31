//! The turn port: [`TurnRepo`].

use crate::error::StoreError;
use crate::ids::{CaptureId, TurnId};
use crate::turn::Turn;
use async_trait::async_trait;
use jiff::Timestamp;

/// Conversation turns.
#[async_trait]
pub trait TurnRepo: Send + Sync {
    /// Stores a turn.
    async fn add_turn(&self, turn: &Turn) -> Result<(), StoreError>;
    /// Stores a turn unless one with its id exists; `true` when it was new.
    async fn add_turn_once(&self, turn: &Turn) -> Result<bool, StoreError>;
    /// Turns in a channel at or after `since`, oldest first, at most `limit` (the newest ones).
    async fn recent_turns(
        &self,
        channel: &str,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError>;
    /// The **oldest** `limit` turns in a channel strictly after `after`, oldest
    /// first, plus every further turn with the same `at` as the last of them (so
    /// a time watermark never cuts through a tie); turns sharing an `at` come in
    /// the order of their ids. `limit` 0 gives nothing.
    async fn turns_after(
        &self,
        channel: &str,
        after: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError>;
    /// Turns in every channel at or after `since`, oldest first, at most `limit` (the
    /// newest ones), except the channels whose name starts with one of `exclude_prefixes`
    /// or equals one of `exclude_exact` — the user's conversation across platforms, minus
    /// the API sessions (`api:`) and the machine channels (`eval`, `cli`).
    async fn recent_turns_excluding(
        &self,
        exclude_prefixes: &[&str],
        exclude_exact: &[&str],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError>;
    /// The newest `limit` turns in a channel strictly before `before`, oldest first —
    /// the conversation a golden case carries: what was said before the
    /// message the case was saved from.
    async fn turns_before(
        &self,
        channel: &str,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError>;
    /// Raises every `Normal` turn of the capture to `Sensitive`; returns how many changed.
    /// Raise-only: a `Sensitive` turn is never touched and nothing is ever lowered.
    async fn raise_turn_sensitivity(&self, capture: CaptureId) -> Result<u64, StoreError>;
    /// The same for turns by id (a session's turns, which carry no capture of their own).
    async fn raise_turns_sensitivity(&self, ids: &[TurnId]) -> Result<u64, StoreError>;
}
