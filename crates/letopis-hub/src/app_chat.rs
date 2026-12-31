//! The app platform's wiring: whether the hub needs a chat router at all —
//! Discord, Telegram or the app (`[web]`) each need one — and the `app` gateway
//! registered on the router when `[web]` is configured.

use std::sync::Arc;

use letopis_config::Config;
use letopis_core::chat::APP_PLATFORM;
use letopis_core::ports::{AppOutbox, Clock};

use crate::chat_router::ChatRouter;

/// Whether the hub needs the chat router: any of the three — Discord with a token,
/// Telegram with a section, the app with `[web]` — needs one; with none, the hub
/// keeps the CLI's `NullChat` and no listener runs.
#[must_use]
pub fn wants_chat_router(discord_token_set: bool, telegram: bool, config: &Config) -> bool {
    discord_token_set || telegram || config.web.is_some()
}

/// Registers the app gateway on `router` when `[web]` is configured: every receipt,
/// answer, card and edit then writes a row of the web chat's outbox. Without `[web]`
/// the router is returned untouched, so `app:owner` stays refused.
#[must_use]
pub fn with_app_platform(
    router: ChatRouter,
    config: &Config,
    outbox: Arc<dyn AppOutbox>,
    clock: Arc<dyn Clock>,
) -> ChatRouter {
    if config.web.is_none() {
        return router;
    }
    router.with(
        APP_PLATFORM,
        Arc::new(letopis_web::chat::AppChat::new(outbox, clock)),
    )
}
