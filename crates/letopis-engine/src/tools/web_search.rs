//! The `web_search` tool: one search backend behind one tool, the per-answer search
//! budget, and the privacy rules over what a query may contain.

use super::{Tool, ToolCtx, string_arg};
use async_trait::async_trait;
use letopis_core::item::Sensitivity;
use letopis_core::model::{ModelCall, Role};
use letopis_core::ports::{SearchBackendKind, WebSearch};
use serde_json::Value;
use std::sync::Arc;

/// The most `web_search` results kept, per search.
const MAX_SEARCH_RESULTS: usize = 5;
/// Longest result title kept (rule R13).
const SEARCH_TITLE_CAP: usize = 200;
/// Longest result snippet kept (rule R13).
const SEARCH_SNIPPET_CAP: usize = 400;
/// Longest search query sent (rule R13).
const SEARCH_QUERY_CAP: usize = 300;

/// Searches the web: `web_search {"query": str}`. At most the answer's
/// search budget (`AnswerState::searches_left`) searches; every search is logged like a
/// model call. The results' URLs join [`ToolCtx::allowed_urls`], so `fetch_page` may
/// read them. Privacy: a `Sensitive` answer never sends the model's query — which
/// may mix in local item text — and a provider (cloud) search is not used at all; an API
/// search goes out with the user's own words alone.
pub struct WebSearchTool {
    backend: Arc<dyn WebSearch>,
}

impl WebSearchTool {
    /// The tool over one search backend.
    pub fn new(backend: Arc<dyn WebSearch>) -> Self {
        Self { backend }
    }
}

/// The backend is not printable; the settings are not here either.
impl std::fmt::Debug for WebSearchTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSearchTool")
            .field("backend", &self.backend.name())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn describe(&self) -> &str {
        "web_search {\"query\": str} — search the web for a fact the knowledge does not \
         have (opening hours, product pages, prices, anything current); returns numbered \
         results (title, url, snippet); a result's URL may then be fetched with fetch_page"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let query = string_arg(args, "query")?;
        // Privacy first: what may go out, and to which kind of backend.
        let sensitivity = *ctx
            .sensitivity
            .lock()
            .map_err(|_| "the sensitivity record is broken".to_string())?;
        let sent = if sensitivity == Sensitivity::Sensitive {
            if self.backend.backend() == SearchBackendKind::Provider {
                return Err(
                    "provider search is not used for a sensitive answer; answer from the \
                     knowledge you have"
                        .to_string(),
                );
            }
            // An API search sends the user's own words alone — never the model's query,
            // which may mix in `Sensitive` item text.
            cap_chars(&ctx.state.user_words, SEARCH_QUERY_CAP)
        } else {
            cap_chars(&query, SEARCH_QUERY_CAP)
        };
        if sent.trim().is_empty() {
            return Err("the search query is empty; ask with the user's own words".to_string());
        }
        // The budget: the answer's searches, counted down.
        {
            let mut left = ctx
                .state
                .searches_left
                .lock()
                .map_err(|_| "the search budget is broken".to_string())?;
            if *left == 0 {
                return Err(
                    "you have used all your searches for this answer; answer with what you have"
                        .to_string(),
                );
            }
            *left -= 1;
        }
        let started = tokio::time::Instant::now();
        let result = self.backend.search(&sent).await;
        let duration_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        // Logged like a model call: every search shows up in the call
        // log, priced or not. A failed record is logged, never fatal to the answer.
        // The search is *not* charged against the budget guard —
        // the guard tracks priced model-call spend, and a search API reports no cost
        // that could be estimated; the per-answer cap above bounds the usage instead.
        // Should a backend ever report cost, it lands here as a priced call and the
        // guard picks it up on its own.
        let call = ModelCall {
            id: uuid::Uuid::now_v7(),
            role: Role::Search,
            provider: self.backend.name().to_string(),
            model: String::new(),
            ok: result.is_ok(),
            error: result.as_ref().err().map(|e| e.to_string()),
            usage: None,
            cost_source: None,
            duration_ms,
            sensitivity,
            at: ctx.deps.clock.now(),
        };
        if let Err(e) = ctx.deps.store.record(&call).await {
            tracing::warn!(error = %e, "could not record the web search");
        }
        let results = result.map_err(|e| format!("the web search failed: {e}"))?;
        if results.is_empty() {
            return Ok("the web search found nothing for that query.".to_string());
        }
        // The results' URLs join the allowed ones (rule R12 relaxation):
        // `fetch_page` may read them, and the answer may cite them.
        let mut allowed = ctx
            .allowed_urls
            .lock()
            .map_err(|_| "the URL record is broken".to_string())?;
        let mut out = String::new();
        for (index, result) in results.iter().take(MAX_SEARCH_RESULTS).enumerate() {
            if !allowed.contains(&result.url) {
                allowed.push(result.url.clone());
            }
            out.push_str(&format!(
                "[{}] {}\n    {}\n    {}\n",
                index + 1,
                cap_chars(&result.title, SEARCH_TITLE_CAP),
                result.url,
                cap_chars(&result.snippet, SEARCH_SNIPPET_CAP)
            ));
        }
        Ok(out.trim_end().to_string())
    }
}

/// `text` cut to at most `cap` characters, char-safe (rule R13).
fn cap_chars(text: &str, cap: usize) -> String {
    text.chars().take(cap).collect()
}
