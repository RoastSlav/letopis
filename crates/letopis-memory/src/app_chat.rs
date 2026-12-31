//! The web chat outbox, in memory: one counter inside the store's mutex, so `id` and `seq`
//! grow together and a poller that remembers the highest `seq` sees new and changed rows.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::chat::Button;
use letopis_core::error::{DomainError, StoreError};
use letopis_core::ports::{
    APP_MESSAGE_LIMIT_MAX, AppMessage, AppOutbox, NewAppMessage, valid_app_channel,
};

use super::MemoryStore;

/// The read's limit, clamped to 1..=500 rows.
fn clamp_limit(limit: u32) -> u32 {
    limit.clamp(1, APP_MESSAGE_LIMIT_MAX)
}

#[async_trait]
impl AppOutbox for MemoryStore {
    async fn add_app_message(
        &self,
        message: NewAppMessage,
        at: Timestamp,
    ) -> Result<AppMessage, StoreError> {
        if !valid_app_channel(&message.channel) {
            return Err(StoreError::Invalid(DomainError::invalid(
                "app channel",
                format!("{:?} is not app:<local>", message.channel.0),
            )));
        }
        let mut state = self.lock();
        state.app_seq += 1;
        let row = AppMessage {
            id: state.app_seq,
            seq: state.app_seq,
            channel: message.channel,
            direction: message.direction,
            text: message.text,
            buttons: message.buttons,
            lines: message.lines,
            images: message.images,
            reactions: Vec::new(),
            reply_to: message.reply_to,
            at,
            updated_at: at,
            handled_at: None,
        };
        state.app_messages.push(row.clone());
        Ok(row)
    }

    async fn add_app_message_keyed(
        &self,
        message: NewAppMessage,
        key: Option<&str>,
        at: Timestamp,
    ) -> Result<(AppMessage, bool), StoreError> {
        if !valid_app_channel(&message.channel) {
            return Err(StoreError::Invalid(DomainError::invalid(
                "app channel",
                format!("{:?} is not app:<local>", message.channel.0),
            )));
        }
        let mut state = self.lock();
        // A key the channel already filed gives its row back, and files nothing.
        if let Some(key) = key
            && let Some(id) = state
                .app_keys
                .get(&(message.channel.0.clone(), key.to_string()))
                .copied()
        {
            let row = state
                .app_messages
                .iter()
                .find(|m| m.id == id)
                .cloned()
                .ok_or_else(|| StoreError::NotFound(format!("app message {id}")))?;
            return Ok((row, true));
        }
        state.app_seq += 1;
        let row = AppMessage {
            id: state.app_seq,
            seq: state.app_seq,
            channel: message.channel,
            direction: message.direction,
            text: message.text,
            buttons: message.buttons,
            lines: message.lines,
            images: message.images,
            reactions: Vec::new(),
            reply_to: message.reply_to,
            at,
            updated_at: at,
            handled_at: None,
        };
        if let Some(key) = key {
            state
                .app_keys
                .insert((row.channel.0.clone(), key.to_string()), row.id);
        }
        state.app_messages.push(row.clone());
        Ok((row, false))
    }

    async fn mark_app_message_handled(&self, id: i64, at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        let row = state
            .app_messages
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("app message {id}")))?;
        row.handled_at = Some(at);
        Ok(())
    }

    async fn app_message(&self, id: i64) -> Result<Option<AppMessage>, StoreError> {
        Ok(self
            .lock()
            .app_messages
            .iter()
            .find(|m| m.id == id)
            .cloned())
    }

    async fn edit_app_message(
        &self,
        id: i64,
        text: Option<&str>,
        buttons: &[Button],
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let index = state
            .app_messages
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("app message {id}")))?;
        // The seq is taken only once the row is there, as in Postgres: a failed edit spends none.
        state.app_seq += 1;
        let seq = state.app_seq;
        let row = &mut state.app_messages[index];
        if let Some(text) = text {
            row.text = text.to_string();
            row.lines.clear();
        }
        row.buttons = buttons.to_vec();
        row.seq = seq;
        row.updated_at = at;
        Ok(())
    }

    async fn set_app_reaction(
        &self,
        id: i64,
        emoji: &str,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let index = state
            .app_messages
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("app message {id}")))?;
        state.app_seq += 1;
        let seq = state.app_seq;
        let row = &mut state.app_messages[index];
        if on {
            if !row.reactions.iter().any(|e| e == emoji) {
                row.reactions.push(emoji.to_string());
            }
        } else {
            row.reactions.retain(|e| e != emoji);
        }
        row.seq = seq;
        row.updated_at = at;
        Ok(())
    }

    async fn app_messages_after(
        &self,
        channel: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        let mut rows: Vec<AppMessage> = self
            .lock()
            .app_messages
            .iter()
            .filter(|m| m.channel.0 == channel && m.seq > after_seq)
            .cloned()
            .collect();
        rows.sort_by_key(|m| m.seq);
        rows.truncate(clamp_limit(limit) as usize);
        Ok(rows)
    }

    async fn app_messages_recent(
        &self,
        channel: &str,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        let mut rows: Vec<AppMessage> = self
            .lock()
            .app_messages
            .iter()
            .filter(|m| m.channel.0 == channel)
            .cloned()
            .collect();
        rows.sort_by_key(|m| m.id);
        let start = rows.len().saturating_sub(clamp_limit(limit) as usize);
        rows.drain(..start);
        Ok(rows)
    }

    async fn app_messages_before(
        &self,
        channel: &str,
        before_id: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        let mut rows: Vec<AppMessage> = self
            .lock()
            .app_messages
            .iter()
            .filter(|m| m.channel.0 == channel && m.id < before_id)
            .cloned()
            .collect();
        rows.sort_by_key(|m| m.id);
        let start = rows.len().saturating_sub(clamp_limit(limit) as usize);
        rows.drain(..start);
        Ok(rows)
    }

    async fn app_max_seq(&self, channel: &str) -> Result<i64, StoreError> {
        Ok(self
            .lock()
            .app_messages
            .iter()
            .filter(|m| m.channel.0 == channel)
            .map(|m| m.seq)
            .max()
            .unwrap_or(0))
    }
}
