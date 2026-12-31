//! Web search: the answer step's `web_search` tool reaches the web
//! through this port. Two kinds of backend, chosen in the configuration: the model
//! provider's own search (the Codex CLI's built-in web search) and a search API (Brave
//! Search, SearXNG). Implemented by `letopis-llm` (provider search) and
//! `letopis-fetch` (search APIs); the engine depends only on this port (rule R1).

use crate::error::WebSearchError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// One web search result: what the page is, where it is, and a snippet of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// The result's title.
    pub title: String,
    /// The result's URL — the engine keeps it, so the answer may cite it and
    /// `fetch_page` may read it.
    pub url: String,
    /// A short snippet of the page.
    pub snippet: String,
}

/// The most results kept from one search.
pub const MAX_RESULTS: usize = 5;
/// Longest title kept (rule R13).
pub const TITLE_CAP: usize = 200;
/// Longest snippet kept (rule R13).
pub const SNIPPET_CAP: usize = 400;

impl SearchResult {
    /// One result with the title and snippet capped char-safely (rule R13); the URL
    /// travels as given.
    pub fn capped(title: &str, url: String, snippet: &str) -> Self {
        Self {
            title: title.chars().take(TITLE_CAP).collect(),
            url,
            snippet: snippet.chars().take(SNIPPET_CAP).collect(),
        }
    }
}

/// The one search result URL rule, shared by every backend: a trimmed
/// http(s) URL with a host — never relative, never empty, never with whitespace
/// or control characters. The authority is what stands before the first `/`,
/// `?` or `#`; after its last `@`, the part before the port must not be empty
/// (`[::1]:80` stays valid). `None` when the raw value is not such a URL; the
/// returned slice is the trimmed one, which is what backends store.
pub fn result_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))?;
    if rest.is_empty() {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    // The host: the authority before the first path/query/fragment mark, after
    // its last `@`, minus the port — never empty.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let after_at = authority
        .rsplit_once('@')
        .map_or(authority, |(_, after)| after);
    let host = after_at.rsplit_once(':').map_or(after_at, |(host, _)| host);
    if host.is_empty() {
        return None;
    }
    Some(trimmed)
}

#[cfg(test)]
mod tests {
    use super::result_url;

    /// The one URL rule: trimmed http(s) with a host; relative, empty,
    /// whitespace or control URLs are refused, and the trimmed slice is returned.
    #[test]
    fn result_url_accepts_only_http_with_a_host() {
        assert_eq!(
            result_url("https://ok.example/page"),
            Some("https://ok.example/page")
        );
        assert_eq!(
            result_url("  https://ok.example/page  "),
            Some("https://ok.example/page")
        );
        assert_eq!(
            result_url("HTTP://OK.example/x"),
            Some("HTTP://OK.example/x")
        );
        assert_eq!(result_url("http://"), None);
        assert_eq!(result_url("https:///x"), None);
        assert_eq!(result_url("https://?q=1"), None);
        assert_eq!(result_url("https://#frag"), None);
        assert_eq!(result_url("file:///etc/passwd"), None);
        assert_eq!(result_url("../etc/passwd"), None);
        assert_eq!(result_url(""), None);
        assert_eq!(result_url("https://ok.example/pa th"), None);
        assert_eq!(result_url("https://ok.example/pa\tth"), None);
        // The host must be there: an empty one after the scheme, after an `@`,
        // or with only a port is refused; `[::1]:80` keeps its host.
        assert_eq!(result_url("http://:80"), None);
        assert_eq!(result_url("http://user@"), None);
        assert_eq!(result_url("http://user@:80/x"), None);
        assert_eq!(result_url("http://user@/x"), None);
        assert_eq!(result_url("http://user@?q"), None);
        assert_eq!(result_url("http://user@#f"), None);
        assert_eq!(
            result_url("https://user@ok.example/x"),
            Some("https://user@ok.example/x")
        );
        assert_eq!(result_url("http://[::1]:80/x"), Some("http://[::1]:80/x"));
        assert_eq!(result_url("https://ok.example/a\u{1}b"), None);
    }
}

/// The kind of search backend. The privacy rules depend on it: a
/// provider search is a cloud call and is never used for a `Sensitive` answer; an API
/// search is allowed with only the user's own words in the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchBackendKind {
    /// The model provider's own search (the Codex CLI's built-in web search).
    Provider,
    /// A search API (Brave Search, SearXNG).
    Api,
}

/// Web search for the answer step.
#[async_trait]
pub trait WebSearch: Send + Sync {
    /// The backend's configured name, recorded with every search.
    fn name(&self) -> &str;
    /// Which kind of backend this is (the privacy rules depend on it).
    fn backend(&self) -> SearchBackendKind;
    /// One search. `Err` is reported to the model as the tool result.
    ///
    /// # Errors
    ///
    /// [`WebSearchError`] when the backend could not answer.
    async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebSearchError>;
}
