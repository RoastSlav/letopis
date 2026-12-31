//! The app chat: the hub's [`ChatGateway`] over the web chat's outbox
//! ([`AppChat`](gateway::AppChat)), the inbound helper that turns what the user
//! types or presses into `Inbound` events ([`AppInbound`](inbound::AppInbound)) and
//! the JSON routes the chat page talks to ([`routes`](routes::routes),
//! [`upload`](upload::routes)).

pub mod gateway;
pub mod inbound;
pub mod json;
pub mod routes;
pub mod upload;

pub use gateway::AppChat;
pub use inbound::{AppInbound, AppSendError};

use letopis_core::chat::ChannelRef;
use letopis_core::ports::valid_app_channel;

/// The one app-channel check `AppChat` and `AppInbound` share: `channel`
/// must be `app:<local>` with a 1-40 character local id, or `refuse` builds the
/// caller's typed refusal. The rule itself lives in
/// [`valid_app_channel`](letopis_core::ports::valid_app_channel), never copied here.
pub(crate) fn validate_channel<E>(
    channel: &ChannelRef,
    refuse: impl FnOnce(&str) -> E,
) -> Result<(), E> {
    if valid_app_channel(channel) {
        Ok(())
    } else {
        Err(refuse(&channel.0))
    }
}
