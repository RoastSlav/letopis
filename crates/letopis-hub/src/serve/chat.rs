//! The one hub build for `serve`: the chat router over the configured platforms
//! and the single [`Hub::build_from`] call — a start with a Discord or Telegram token
//! builds the hub once, so the price refresh is queued once and the registry the hub's own
//! tools read is the one the lanes run.

use std::sync::Arc;

use letopis_chat::{BotApi, DiscordGateway, TelegramGateway};

use crate::app_chat;
use crate::build::{Hub, file_store, install_tls_provider};
use crate::chat_router::ChatRouter;
use crate::clock::SystemClock;
use crate::error::HubError;
use crate::null_chat::NullChat;
use crate::settings::Loaded;

use super::{TELEGRAM_API, telegram_settings};

/// Builds the hub `serve` runs: when the config configures a platform (a Discord token,
/// `[telegram]` or `[web]` — [`app_chat::wants_chat_router`]), the chat router over those
/// platforms' gateways, with the same file store the hub's deps get, goes into the one
/// [`Hub::build_from`] call; with no platform the hub keeps [`NullChat`], as the CLI
/// builds it. Nothing is rebuilt afterwards.
///
/// # Errors
///
/// As [`Hub::build_from`]: [`HubError::Database`] when the store cannot be reached or
/// migrated; [`HubError::Provider`], [`HubError::Models`] or [`HubError::Fetcher`] when an
/// adapter cannot be built; anything the services themselves report.
pub async fn build_for_serve(loaded: Loaded) -> Result<Hub, HubError> {
    install_tls_provider();
    let token = loaded.config.discord.token.expose().trim().to_string();
    let telegram = telegram_settings(&loaded.config);
    if !app_chat::wants_chat_router(!token.is_empty(), telegram.is_some(), &loaded.config) {
        return Hub::build_from(loaded, Arc::new(NullChat)).await;
    }
    // One router over the platforms that are configured; receipts and answers go out
    // through it, by the platform prefix of the channel. The app platform joins when
    // `[web]` is configured.
    let mut router = ChatRouter::new();
    if !token.is_empty() {
        router = router.with(
            letopis_chat::convert::PLATFORM,
            Arc::new(DiscordGateway::connect(
                &token,
                file_store(&loaded.config),
                loaded.config.discord.owner_id,
            )),
        );
    }
    if let Some((token, owner_id)) = &telegram {
        router = router.with(
            letopis_chat::telegram::PLATFORM,
            Arc::new(TelegramGateway::new(
                BotApi::new(TELEGRAM_API, token),
                *owner_id,
                file_store(&loaded.config),
            )),
        );
    }
    let router = app_chat::with_app_platform(
        router,
        &loaded.config,
        Arc::new(loaded.store.clone()),
        Arc::new(SystemClock::new(loaded.config.general.time_zone.clone())),
    );
    Hub::build_from(loaded, Arc::new(router)).await
}
