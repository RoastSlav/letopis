//! The search-API backend: one generic adapter for two APIs — the Brave
//! Search API and a SearXNG instance (JSON format). The engine reaches it through the
//! [`WebSearch`] port; the answer's `web_search` tool is on by default when one is
//! configured. Results come back as title + URL + snippet, capped (rule R13).

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use letopis_core::error::WebSearchError;
use letopis_core::ports::{MAX_RESULTS, SearchBackendKind, SearchResult, WebSearch, result_url};
use reqwest::header::{HeaderMap, HeaderValue};

/// Which search API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiSearchKind {
    /// The Brave Search API.
    Brave,
    /// A SearXNG metasearch instance (JSON format).
    SearXng,
}

/// How a search API is configured.
#[derive(Clone)]
pub struct ApiSearchSettings {
    /// Which API.
    pub kind: ApiSearchKind,
    /// The SearXNG instance URL (required for [`ApiSearchKind::SearXng`]), or a Brave
    /// endpoint override.
    pub base_url: Option<String>,
    /// The Brave API key (required for [`ApiSearchKind::Brave`]).
    pub api_key: Option<String>,
    /// Seconds one whole request may take.
    pub timeout_secs: u64,
}

/// The settings as they print: the API key never appears in a log
/// line — a `Debug` that leaks a secret is how secrets end up in logs.
impl fmt::Debug for ApiSearchSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiSearchSettings")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| "<redacted>".to_string()),
            )
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

/// The Brave Search API endpoint, when the config does not override it.
const DEFAULT_BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
/// Most bytes of one search reply read: a huge or endless body is
/// refused, not buffered.
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;

/// A search API as a [`WebSearch`] backend: one request per search, the reply parsed
/// into capped results (rule R13).
pub struct ApiSearch {
    settings: ApiSearchSettings,
    client: reqwest::Client,
}

impl ApiSearch {
    /// Builds the backend from its settings. Fails only when the HTTP client cannot be
    /// built.
    ///
    /// # Errors
    ///
    /// [`WebSearchError::Unavailable`] when the HTTP client cannot be built.
    pub fn new(settings: ApiSearchSettings) -> Result<Self, WebSearchError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(settings.timeout_secs))
            // A redirect is never followed, so the subscription
            // token never travels to another host — the configured endpoint answers,
            // or nothing does.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| WebSearchError::Unavailable(format!("http client: {e}")))?;
        Ok(Self { settings, client })
    }
}

#[async_trait]
impl WebSearch for ApiSearch {
    fn name(&self) -> &str {
        match self.settings.kind {
            ApiSearchKind::Brave => "brave",
            ApiSearchKind::SearXng => "searxng",
        }
    }

    fn backend(&self) -> SearchBackendKind {
        SearchBackendKind::Api
    }

    async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebSearchError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(WebSearchError::BadResponse("the query is empty".into()));
        }
        let (url, headers) = self.request(query)?;
        let mut response = self
            .client
            .get(&url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| WebSearchError::Unavailable(format!("the search endpoint: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            return Err(WebSearchError::Unavailable(format!(
                "the search endpoint answered HTTP {}",
                status.as_u16()
            )));
        }
        // The body is read as bytes capped at [`MAX_REPLY_BYTES`],
        // not buffered whole.
        let mut bytes = Vec::new();
        loop {
            let chunk = response
                .chunk()
                .await
                .map_err(|e| WebSearchError::BadResponse(format!("the reply: {e}")))?;
            let Some(chunk) = chunk else { break };
            if bytes.len() + chunk.len() > MAX_REPLY_BYTES {
                return Err(WebSearchError::BadResponse(
                    "the reply is larger than the cap".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| WebSearchError::BadResponse(format!("the reply is not JSON: {e}")))?;
        parse_results(self.settings.kind, &body)
    }
}

impl ApiSearch {
    /// The request for one query: URL and headers, per API.
    fn request(&self, query: &str) -> Result<(String, HeaderMap), WebSearchError> {
        let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
        match self.settings.kind {
            ApiSearchKind::Brave => {
                let base = self
                    .settings
                    .base_url
                    .as_deref()
                    .unwrap_or(DEFAULT_BRAVE_URL);
                let key = self.settings.api_key.as_deref().ok_or_else(|| {
                    WebSearchError::Unavailable("the Brave Search API needs a key".to_string())
                })?;
                let mut headers = HeaderMap::new();
                headers.insert("accept", HeaderValue::from_static("application/json"));
                headers.insert(
                    "x-subscription-token",
                    HeaderValue::from_str(key)
                        .map_err(|e| WebSearchError::Unavailable(format!("the API key: {e}")))?,
                );
                Ok((format!("{base}?q={encoded}&count={MAX_RESULTS}"), headers))
            }
            ApiSearchKind::SearXng => {
                let base = self.settings.base_url.as_deref().ok_or_else(|| {
                    WebSearchError::Unavailable("SearXNG needs the instance URL".to_string())
                })?;
                Ok((
                    format!(
                        "{}/search?q={encoded}&format=json",
                        base.trim_end_matches('/')
                    ),
                    HeaderMap::new(),
                ))
            }
        }
    }
}

/// One raw result, parsed leniently: the URL is required, the rest is capped.
fn result_at(item: &serde_json::Value, snippet_key: &str) -> Option<SearchResult> {
    // The one URL rule (core): only http(s) with a host survive — a
    // `javascript:` or `file:` URL in a reply is dropped, never shown to the
    // model. The stored URL is the trimmed slice.
    let url = result_url(item.get("url")?.as_str()?)?;
    Some(SearchResult::capped(
        item.get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        url.to_string(),
        item.get(snippet_key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    ))
}

/// The reply parsed into results: Brave keeps them under `web.results` with
/// `description` snippets, SearXNG under `results` with `content` snippets. Every
/// entry is validated and capped (rule R13): the valid ones are kept first, then
/// the list is cut at [`MAX_RESULTS`].
fn parse_results(
    kind: ApiSearchKind,
    body: &serde_json::Value,
) -> Result<Vec<SearchResult>, WebSearchError> {
    let items = match kind {
        ApiSearchKind::Brave => body
            .pointer("/web/results")
            .and_then(serde_json::Value::as_array),
        ApiSearchKind::SearXng => body.get("results").and_then(serde_json::Value::as_array),
    };
    let Some(items) = items else {
        return Err(WebSearchError::BadResponse(
            "the reply holds no results list".into(),
        ));
    };
    let snippet_key = match kind {
        ApiSearchKind::Brave => "description",
        ApiSearchKind::SearXng => "content",
    };
    let mut out: Vec<SearchResult> = Vec::new();
    for item in items {
        if out.len() >= MAX_RESULTS {
            break;
        }
        if let Some(result) = result_at(item, snippet_key) {
            out.push(result);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings' `Debug` redacts the API key — a log line never
    /// carries the secret.
    #[test]
    fn the_settings_debug_redacts_the_api_key() {
        let settings = ApiSearchSettings {
            kind: ApiSearchKind::Brave,
            base_url: None,
            api_key: Some("BSA-secret-key".to_string()),
            timeout_secs: 10,
        };
        let printed = format!("{settings:?}");
        assert!(
            !printed.contains("BSA-secret-key"),
            "the key is not in the Debug: {printed}"
        );
        assert!(
            printed.contains("<redacted>"),
            "the key says it is redacted: {printed}"
        );
    }

    /// Only http(s) result URLs survive — `javascript:`, `file:`
    /// and relative URLs are dropped, not shown to the model.
    #[test]
    fn only_http_urls_are_results() {
        let body = serde_json::json!({
            "web": {"results": [
                {"title": "good", "url": "https://ok.example/page", "description": "s"},
                {"title": "script", "url": "javascript:alert(1)", "description": "s"},
                {"title": "file", "url": "file:///etc/passwd", "description": "s"},
                {"title": "relative", "url": "../etc/passwd", "description": "s"}
            ]}
        });
        let results = parse_results(ApiSearchKind::Brave, &body).unwrap();
        assert_eq!(results.len(), 1, "only the http URL survives: {results:?}");
        assert_eq!(results[0].url, "https://ok.example/page");
    }

    /// A bad URL does not cost a result slot: the valid ones are kept first,
    /// then the list is cut at the cap — one `file:` URL before five good ones
    /// still leaves five.
    #[test]
    fn a_bad_url_does_not_cost_a_result_slot() {
        let mut entries = vec![serde_json::json!({
            "title": "bad", "url": "file:///etc/passwd", "description": "s"
        })];
        for index in 0..5 {
            entries.push(serde_json::json!({
                "title": format!("good {index}"),
                "url": format!("https://ok.example/{index}"),
                "description": "s"
            }));
        }
        let body = serde_json::json!({"web": {"results": entries}});
        let results = parse_results(ApiSearchKind::Brave, &body).unwrap();
        assert_eq!(results.len(), MAX_RESULTS, "{results:?}");
        assert!(
            results
                .iter()
                .all(|result| result.url.starts_with("https://ok.example/")),
            "{results:?}"
        );
    }
}
