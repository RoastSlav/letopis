//! Chat adapters: the Discord gateway (twilight) implementing `ChatGateway` and calling an
//! `InboundHandler`, the Telegram Bot API client and long-poll listener, and the ntfy
//! `Notifier`.

pub mod commands;
pub mod convert;
pub mod discord;
pub mod gateway;
pub mod ntfy;
pub mod split;
pub mod telegram;

pub use discord::DiscordGateway;
pub use gateway::DiscordListener;
pub use ntfy::NtfyNotifier;
pub use telegram::{BotApi, TelegramChat, TelegramGateway, TelegramPoller};
