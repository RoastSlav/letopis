//! The null chat gateway: logs what would be sent and returns a dummy [`MessageRef`].
//! The CLI uses it, and the hub runs over it when no Discord token is set.

use async_trait::async_trait;
use letopis_core::chat::{InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::ChatGateway;

/// How much of a message the log shows (chat status lines are capped at 200 chars, R13).
const LOG_CAP: usize = 200;

/// A chat gateway that goes nowhere: every send, edit and reaction is logged, and every
/// send answers with a dummy [`MessageRef`] in the message's own channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullChat;

impl NullChat {
    /// The first [`LOG_CAP`] characters of `text`, for the log.
    fn head(text: &str) -> String {
        text.chars().take(LOG_CAP).collect()
    }
}

#[async_trait]
impl ChatGateway for NullChat {
    /// Logs the message and returns a dummy ref in its channel. Never fails.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        tracing::info!(
            channel = %message.channel, text = %Self::head(&message.text),
            "chat (null): message"
        );
        Ok(MessageRef {
            channel: message.channel,
            id: "null".to_string(),
        })
    }

    /// Logs the edit. Never fails.
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        tracing::info!(
            message = %target.id, text = %Self::head(&message.text),
            "chat (null): edit"
        );
        Ok(())
    }

    /// Logs the reaction. Never fails.
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        tracing::info!(message = %target.id, emoji, "chat (null): react");
        Ok(())
    }

    /// Logs the reaction removal. Never fails.
    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        tracing::info!(message = %target.id, emoji, "chat (null): unreact");
        Ok(())
    }

    /// Logs the response to a command or button press. Never fails.
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        tracing::info!(
            interaction = %interaction.id, text = %Self::head(&message.text),
            "chat (null): respond"
        );
        Ok(())
    }

    /// Logs the acknowledgement of a button press. Never fails.
    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
        tracing::info!(interaction = %interaction.id, "chat (null): acknowledge");
        Ok(())
    }
}
