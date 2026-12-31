//! The plugin's configuration (`[plugins.finance.config]`), validated in `initialize`.

use rust_decimal::Decimal;
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;

/// The real API base.
pub const DEFAULT_API_BASE: &str = "https://api.enablebanking.com";

/// A configuration problem; always names the key, never echoes a value.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    /// A required key is absent.
    #[error("config key `{0}` is missing")]
    Missing(&'static str),
    /// A key has the wrong type or form.
    #[error("config key `{0}` {1}")]
    Invalid(&'static str, &'static str),
}

/// The validated configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The Enable Banking application id (the token's `kid`).
    pub application_id: Uuid,
    /// The https URL registered on the application, where banks send the user back.
    pub redirect_url: Url,
    /// The default country for institution lists.
    pub country: String,
    /// The API base; tests point it at a fake server.
    pub api_base: Url,
    /// Whether booked credits become money-in captures (`money_in_captures`).
    pub money_in_captures: bool,
    /// The smallest credit captured (`money_in_min`), in the transaction's currency.
    pub money_in_min: Decimal,
}

fn text<'a>(
    map: &'a Map<String, Value>,
    key: &'static str,
) -> Result<Option<&'a str>, ConfigError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim())),
        Some(_) => Err(ConfigError::Invalid(key, "must be a non-empty string")),
    }
}

impl Config {
    /// Reads and validates the config object.
    pub fn from_map(map: &Map<String, Value>) -> Result<Self, ConfigError> {
        let application_id = text(map, "application_id")?
            .ok_or(ConfigError::Missing("application_id"))?
            .parse::<Uuid>()
            .map_err(|_| ConfigError::Invalid("application_id", "must be a UUID"))?;
        let redirect_url = text(map, "redirect_url")?
            .ok_or(ConfigError::Missing("redirect_url"))?
            .parse::<Url>()
            .ok()
            .filter(|u| u.scheme() == "https" && u.has_host())
            .ok_or(ConfigError::Invalid("redirect_url", "must be an https URL"))?;
        let country = text(map, "country")?.unwrap_or("BG").to_ascii_uppercase();
        if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(ConfigError::Invalid(
                "country",
                "must be a two-letter country code",
            ));
        }
        let api_base = text(map, "api_base")?
            .unwrap_or(DEFAULT_API_BASE)
            .parse::<Url>()
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
            .ok_or(ConfigError::Invalid("api_base", "must be an http(s) URL"))?;
        let money_in_captures = match map.get("money_in_captures") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Err(ConfigError::Invalid(
                    "money_in_captures",
                    "must be a boolean",
                ));
            }
        };
        let money_in_min = match text(map, "money_in_min")? {
            // The default: 20, the same number for every currency.
            None => Decimal::new(20, 0),
            Some(t) => t
                .parse()
                .map_err(|_| ConfigError::Invalid("money_in_min", "must be a number"))?,
        };
        Ok(Self {
            application_id,
            redirect_url,
            country,
            api_base,
            money_in_captures,
            money_in_min,
        })
    }
}
