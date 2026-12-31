//! The attention ledger port.

use crate::attention::{Ask, NewAsk};
use crate::chat::MessageRef;
use crate::error::StoreError;
use crate::ids::AskId;
use async_trait::async_trait;
use jiff::Timestamp;

/// The attention ledger: every card with answer buttons, what the user was asked and
/// how they answered. Bookkeeping like the review state: never in the change log, never
/// undone. A subject that does not exist is [`StoreError::NotFound`] in the memory store;
/// the Postgres store's foreign keys fail the write.
#[async_trait]
pub trait AttentionRepo: Send + Sync {
    /// Records one ask at `at`; returns it with its id and `asked_at = at`.
    async fn record_ask(&self, ask: NewAsk, at: Timestamp) -> Result<Ask, StoreError>;
    /// Stamps the answer on an ask: `answered_at = at` and `answer`. An unknown ask is
    /// [`StoreError::NotFound`]. Answering twice replaces the answer.
    async fn record_answer(&self, id: AskId, answer: &str, at: Timestamp)
    -> Result<(), StoreError>;
    /// Every ask recorded at or after `since`, oldest first.
    async fn asks_since(&self, since: Timestamp) -> Result<Vec<Ask>, StoreError>;
    /// Every ask that went out as the chat message `message` — its channel and id (the evening review is one message with an ask per card, and a button press
    /// finds its own message's asks, never another platform's with the same number), oldest
    /// first; asks recorded together come back in the order they were recorded. A row with
    /// no channel (an ask from before the app chat) matches any channel that is not on the
    /// `app` platform. An unknown message is an empty list.
    async fn asks_for_message(&self, message: &MessageRef) -> Result<Vec<Ask>, StoreError>;
}
