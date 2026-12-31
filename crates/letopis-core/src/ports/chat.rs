//! Chat and notification ports, implemented by `letopis-chat`.

use crate::chat::{Inbound, InteractionRef, MessageRef, Outbound, Push};
use crate::error::ChatError;
use async_trait::async_trait;

/// Sending to the chat platform.
#[async_trait]
pub trait ChatGateway: Send + Sync {
    /// Sends a message; returns the last message sent when the text was split.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError>;
    /// Replaces a message's text and buttons.
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError>;
    /// Adds a reaction (a quick "saved" ✓).
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError>;
    /// Removes the bot's own reaction from a message (the watching 👀 goes off
    /// when the capture's work ends). Removing a reaction that is not there is
    /// not an error the caller must handle specially — adapters answer what the
    /// platform answers, and callers log a failure without giving up.
    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError>;
    /// Answers a command or button press.
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError>;
    /// Acknowledges a button press whose follow-up goes elsewhere — a channel message
    /// plus a message edit. The platform shows "This interaction failed"
    /// after a few seconds unless every press gets exactly one response, and a component
    /// press that ends in a message edit uses the deferred-update acknowledgement
    /// instead of a message answer.
    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError>;
}

/// Receives what arrives from the platform. Implemented by the engine; the chat adapter calls it.
#[async_trait]
pub trait InboundHandler: Send + Sync {
    /// Handles one event. Must return quickly: slow work goes to the job queue.
    async fn handle(&self, event: Inbound);
}

/// One-way pushes (ntfy).
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Sends a push.
    async fn push(&self, push: &Push) -> Result<(), ChatError>;
}
