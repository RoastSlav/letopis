//! The Telegram side: the Bot API client, the update types, the pure conversion of an update
//! into an inbound message, and the long-poll listener. No Telegram crate: the Bot
//! API is plain JSON over the workspace `reqwest`. The outbound side is the
//! [`TelegramGateway`] with its HTML converter and reaction set.

pub mod api;
pub mod commands;
pub mod convert;
pub mod gateway;
pub mod html;
pub mod poll;
pub mod reactions;
pub mod types;

pub use api::BotApi;
pub use commands::TelegramChat;
pub use gateway::TelegramGateway;
pub use poll::{Backoff, TelegramPoller};

/// The platform prefix of every Telegram ref (`telegram:<chat id>`).
pub const PLATFORM: &str = "telegram";

/// A Telegram chat id as a typed ref (`telegram:<id>`).
pub fn channel_ref(chat_id: i64) -> letopis_core::chat::ChannelRef {
    letopis_core::chat::ChannelRef::on(PLATFORM, &chat_id.to_string())
}

/// The Bot API's download limit for one file (20 MB).
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
