//! The `[channels]` section: where the messages nobody asked for go. `home` is an ordered
//! list of platform names; the first one that takes the message wins.

use serde::Deserialize;

use crate::ConfigError;

/// The platform that is always configured (`[discord]` is a required section).
const DISCORD: &str = "discord";
/// The platform configured by the optional `[telegram]` section.
const TELEGRAM: &str = "telegram";
/// The platform configured by the optional `[web]` section: the app chat.
const APP: &str = "app";

/// The channels settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channels {
    /// The platforms whose owner chat receives proactive messages, in the order they are
    /// tried. Default `["discord"]`; an empty list means no home at all.
    pub home: Vec<String>,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            home: vec!["discord".to_string()],
        }
    }
}

/// The raw `[channels]` section.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawChannels {
    /// Platform names, in order.
    pub(crate) home: Option<Vec<String>>,
}

/// Builds [`Channels`] from the optional section: defaults when absent; every entry a
/// configured platform (`telegram` only when its section exists, `app` only when
/// `[web]` exists), none twice.
///
/// # Errors
///
/// [`ConfigError::Invalid`] at `channels.home` for an empty, unknown, unconfigured or
/// repeated entry.
pub(crate) fn build_channels(
    raw: Option<&RawChannels>,
    telegram_configured: bool,
    web_configured: bool,
) -> Result<Channels, ConfigError> {
    let mut configured: Vec<&str> = vec![DISCORD];
    if telegram_configured {
        configured.push(TELEGRAM);
    }
    if web_configured {
        configured.push(APP);
    }
    let Some(home) = raw.and_then(|raw| raw.home.clone()) else {
        return Ok(Channels::default());
    };
    let invalid = |message: String| ConfigError::Invalid {
        path: "channels.home".to_string(),
        message,
    };
    for (index, name) in home.iter().enumerate() {
        if name.trim().is_empty() {
            return Err(invalid("an entry is empty".to_string()));
        }
        if !configured.contains(&name.as_str()) {
            // The entry may be anything (a secret typed into the wrong key): never
            // shown; the configured platform names are names, and stay.
            return Err(invalid(format!(
                "an entry is not a configured platform (configured: {})",
                configured.join(", ")
            )));
        }
        if home[..index].contains(name) {
            return Err(invalid(format!("\"{name}\" is listed twice")));
        }
    }
    Ok(Channels { home })
}
