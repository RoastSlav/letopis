//! The home list from the config: `[channels] home` names platforms; each becomes that
//! platform's `<platform>:owner` ref, in the configured order.

use letopis_config::Config;
use letopis_core::chat::ChannelRef;

/// The user refs `[channels] home` lists, in order; the engine tries them in this order.
#[must_use]
pub fn home_refs(config: &Config) -> Vec<ChannelRef> {
    config
        .channels
        .home
        .iter()
        .map(|platform| ChannelRef::owner(platform))
        .collect()
}
