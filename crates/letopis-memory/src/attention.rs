//! The attention ledger.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::attention::{Ask, NewAsk};
use letopis_core::chat::MessageRef;
use letopis_core::error::StoreError;
use letopis_core::ids::AskId;
use letopis_core::ports::AttentionRepo;

use super::MemoryStore;

#[async_trait]
impl AttentionRepo for MemoryStore {
    /// Records one ask at `at`. The Postgres store enforces the foreign keys to `items`
    /// and `proposals`; the memory store checks the same by hand, so both stores fail
    /// the same way on an unknown subject.
    async fn record_ask(&self, ask: NewAsk, at: Timestamp) -> Result<Ask, StoreError> {
        let mut state = self.lock();
        if let Some(item) = ask.subject_item
            && !state.items.contains_key(&item)
        {
            return Err(StoreError::NotFound(format!("item {item}")));
        }
        if let Some(proposal) = ask.subject_proposal
            && !state.proposals.iter().any(|p| p.id == proposal)
        {
            return Err(StoreError::NotFound(format!("proposal {proposal}")));
        }
        let recorded = Ask {
            id: AskId::new(),
            surface: ask.surface,
            subject_item: ask.subject_item,
            subject_proposal: ask.subject_proposal,
            chat_message: ask.chat_message,
            asked_at: at,
            answered_at: None,
            answer: None,
            expires_at: ask.expires_at,
        };
        state.asks.push(recorded.clone());
        Ok(recorded)
    }

    /// Stamps the answer on an ask; an unknown ask is [`StoreError::NotFound`].
    async fn record_answer(
        &self,
        id: AskId,
        answer: &str,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let ask = state
            .asks
            .iter_mut()
            .find(|ask| ask.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("ask {id}")))?;
        ask.answered_at = Some(at);
        ask.answer = Some(answer.to_string());
        Ok(())
    }

    /// Every ask recorded at or after `since`, oldest first.
    async fn asks_since(&self, since: Timestamp) -> Result<Vec<Ask>, StoreError> {
        let state = self.lock();
        let mut asks: Vec<Ask> = state
            .asks
            .iter()
            .filter(|ask| ask.asked_at >= since)
            .cloned()
            .collect();
        asks.sort_by_key(|ask| ask.asked_at);
        Ok(asks)
    }

    /// Every ask that went out as the chat message `message` — its channel and id — in the order they were recorded. An ask with no channel matches any
    /// channel that is not on the `app` platform, as in the Postgres store.
    async fn asks_for_message(&self, message: &MessageRef) -> Result<Vec<Ask>, StoreError> {
        let state = self.lock();
        let mut asks: Vec<Ask> = state
            .asks
            .iter()
            .filter(|ask| match &ask.chat_message {
                Some(recorded) => {
                    recorded.id == message.id
                        && (recorded.channel == message.channel
                            || (recorded.channel.0.is_empty()
                                && !message.channel.0.starts_with("app:")))
                }
                None => false,
            })
            .cloned()
            .collect();
        asks.sort_by_key(|ask| ask.asked_at);
        Ok(asks)
    }
}
