//! The `[search]` section and its builder.

use serde::Deserialize;

use crate::ConfigError;
use crate::model::{SearchApiKind, SearchBackend};
use crate::secret::{self, Refs};

/// The `[search]` section, optional: `backend` picks the kind —
/// `"provider"` (the Codex CLI's built-in web search) or `"api"` (Brave or SearXNG).
/// The rest are the backend's own keys; `build_search` validates them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawSearch {
    /// `"provider"` or `"api"`.
    pub backend: String,
    /// The `codex` binary (provider backend), default `codex`.
    #[serde(default)]
    pub binary: Option<String>,
    /// The model id (provider backend), when the CLI should use a specific one.
    #[serde(default)]
    pub model: Option<String>,
    /// Per-invocation timeout in seconds: the provider's default is 60, the API's is
    /// 10.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// `"brave"` or `"searxng"` (api backend).
    #[serde(default)]
    pub api: Option<String>,
    /// The SearXNG instance URL (required for `searxng`), or a Brave endpoint override.
    #[serde(default)]
    pub base_url: Option<String>,
    /// The Brave API key (required for `brave`; a secret reference).
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Builds the typed search backend from its raw section, resolving the API key secret
/// and validating what each backend needs.
pub(crate) fn build_search(raw: &RawSearch, refs: &Refs<'_>) -> Result<SearchBackend, ConfigError> {
    match raw.backend.as_str() {
        "provider" => Ok(SearchBackend::Provider {
            binary: raw.binary.clone().unwrap_or_else(|| "codex".to_string()),
            model: raw.model.clone(),
            timeout_secs: raw.timeout_secs.unwrap_or(60),
        }),
        "api" => {
            let kind = match raw.api.as_deref() {
                Some("brave") => SearchApiKind::Brave,
                Some("searxng") => SearchApiKind::SearXng,
                // The value may be a secret typed into the wrong key: never shown.
                _ => {
                    return Err(ConfigError::Invalid {
                        path: "search.api".to_string(),
                        message: "unknown search API (brave or searxng)".to_string(),
                    });
                }
            };
            let api_key = match raw.api_key.as_deref() {
                Some(key) => Some(secret::resolve("search.api_key", key, refs)?),
                None if kind == SearchApiKind::Brave => {
                    return Err(ConfigError::Invalid {
                        path: "search.api_key".to_string(),
                        message: "the Brave Search API needs a key".to_string(),
                    });
                }
                None => None,
            };
            if kind == SearchApiKind::SearXng && raw.base_url.is_none() {
                return Err(ConfigError::Invalid {
                    path: "search.base_url".to_string(),
                    message: "SearXNG needs the instance URL (base_url)".to_string(),
                });
            }
            Ok(SearchBackend::Api {
                kind,
                base_url: raw.base_url.clone(),
                api_key,
                // The API backend honours the configured
                // `[search] timeout_secs` too, default 10 s.
                timeout_secs: raw.timeout_secs.unwrap_or(10),
            })
        }
        // The backend name may be a secret typed into the wrong key: never shown.
        _ => Err(ConfigError::Invalid {
            path: "search.backend".to_string(),
            message: "unknown search backend (provider or api)".to_string(),
        }),
    }
}
