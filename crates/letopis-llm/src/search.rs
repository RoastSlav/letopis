//! The provider-search backend: the model provider's own web search —
//! the Codex CLI's built-in search, run with `web_search = "live"` (a top-level config
//! key, checked on this machine against codex-cli 0.174.0 — not a CLI flag). The CLI
//! searches and answers; the answer is asked to be a JSON array of results, parsed
//! here into [`SearchResult`]s (rule R13). The process runs through the
//! [`ProcessExecutor`] (rule R3, argv only).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::error::{FileError, WebSearchError};
use letopis_core::ports::{
    MAX_RESULTS, ProcessExecutor, ProcessSpec, SNIPPET_CAP, SearchBackendKind, SearchResult,
    WebSearch, result_url,
};
use serde::Deserialize;

use crate::codex::{CallFolder, DISABLED_FEATURES, MAX_OUTPUT, base_argv, failure_detail, tail};

/// One `[search]` block of `letopis.example.toml` with `backend = "provider"`.
#[derive(Debug, Clone)]
pub struct CodexSearchSettings {
    /// The configured name, recorded with every search.
    pub name: String,
    /// The `codex` binary.
    pub binary: String,
    /// The model id, when the config names one.
    pub model: Option<String>,
    /// Per-invocation timeout in seconds.
    pub timeout_secs: u64,
    /// Where per-call folders are created and removed.
    pub work_dir: PathBuf,
}

/// The Codex CLI's built-in web search as a [`WebSearch`] backend: one `codex exec`
/// per search, in its own removed-again folder, asked for a JSON array of results.
pub struct CodexSearch {
    settings: CodexSearchSettings,
    executor: Arc<dyn ProcessExecutor>,
}

/// The settings say enough; the executor is not printable.
impl std::fmt::Debug for CodexSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexSearch")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl CodexSearch {
    /// New backend from its settings and the process executor.
    pub fn new(settings: CodexSearchSettings, executor: Arc<dyn ProcessExecutor>) -> Self {
        Self { settings, executor }
    }

    /// The prompt the CLI runs with: search for the query, answer with the JSON array.
    fn prompt(query: &str) -> String {
        format!(
            "Search the web for: {query}\n\n\
             Reply with ONLY a JSON array and nothing else, of the best results for that \
             query:\n[{{\"title\": str, \"url\": str, \"snippet\": str}}]\n\
             At most {MAX_RESULTS} results. Only URLs you saw in the search results; \
             snippets at most {SNIPPET_CAP} characters."
        )
    }

    /// The `codex exec` argv: the provider's hardening, plus `web_search = "live"` —
    /// the built-in web search, on for this call.
    fn argv(&self, work: &std::path::Path, answer: &std::path::Path) -> Vec<String> {
        let mut argv = base_argv(&self.settings.binary, work);
        argv.extend([
            "-c".into(),
            "approval_policy=\"never\"".into(),
            "-c".into(),
            "check_for_update_on_startup=false".into(),
            "-c".into(),
            "web_search=\"live\"".into(),
            "-c".into(),
            "model_reasoning_effort=\"low\"".into(),
        ]);
        for feature in DISABLED_FEATURES {
            argv.push("--disable".into());
            argv.push((*feature).into());
        }
        if let Some(model) = &self.settings.model {
            argv.push("-m".into());
            argv.push(model.clone());
        }
        argv.push("-o".into());
        argv.push(answer.to_string_lossy().into_owned());
        argv.push("-".into());
        argv
    }
}

#[async_trait]
impl WebSearch for CodexSearch {
    fn name(&self) -> &str {
        &self.settings.name
    }

    fn backend(&self) -> SearchBackendKind {
        SearchBackendKind::Provider
    }

    async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebSearchError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(WebSearchError::BadResponse("the query is empty".into()));
        }
        let dir = self
            .settings
            .work_dir
            .join(uuid::Uuid::now_v7().simple().to_string());
        // The guard removes the folder on every path — a failed write, an error, even
        // a cancelled future — so the query never stays behind.
        let _folder = CallFolder::new(dir.clone());
        let work = dir.join("work");
        tokio::fs::create_dir_all(&work)
            .await
            .map_err(|e| WebSearchError::Unavailable(format!("codex work dir: {e}")))?;
        let answer = dir.join("last_message.txt");

        let run = self
            .executor
            .run(ProcessSpec {
                argv: self.argv(&work, &answer),
                stdin: Self::prompt(query).into_bytes(),
                cwd: None,
                timeout_secs: self.settings.timeout_secs,
                max_output: MAX_OUTPUT,
            })
            .await;
        // Read the answer before the folder goes: it lives inside it.
        let output =
            run.map_err(|e: FileError| WebSearchError::Unavailable(format!("codex: {e}")))?;
        if output.timed_out {
            return Err(WebSearchError::Unavailable("codex timed out".into()));
        }
        if output.code != Some(0) {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(WebSearchError::Unavailable(tail(
                &failure_detail(&stderr, &stdout),
                300,
            )));
        }
        let text = tokio::fs::read_to_string(&answer)
            .await
            .map_err(|_| WebSearchError::BadResponse("no last_message.txt".into()))?;
        parse_results(&text)
    }
}

/// One raw result, parsed leniently: the URL is required, the rest is capped.
#[derive(Debug, Deserialize)]
struct RawResult {
    /// The result's title.
    title: Option<String>,
    /// The result's URL.
    url: String,
    /// The result's snippet.
    snippet: Option<String>,
}

/// The CLI's answer parsed into results: a JSON array (fences tolerated, a sentence
/// around it tolerated), every entry validated and capped (rule R13).
fn parse_results(text: &str) -> Result<Vec<SearchResult>, WebSearchError> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("```")
        .and_then(|rest| rest.find('\n').map(|newline| rest[newline + 1..].trim()))
        .unwrap_or(trimmed);
    let body = body.strip_suffix("```").unwrap_or(body).trim();
    let (Some(start), Some(end)) = (body.find('['), body.rfind(']')) else {
        return Err(WebSearchError::BadResponse(
            "the answer holds no JSON array".into(),
        ));
    };
    if end <= start {
        return Err(WebSearchError::BadResponse(
            "the answer's JSON array is malformed".into(),
        ));
    }
    let raw: Vec<RawResult> = serde_json::from_str(&body[start..=end])
        .map_err(|e| WebSearchError::BadResponse(format!("the results are not valid: {e}")))?;
    let mut out: Vec<SearchResult> = Vec::new();
    for raw in raw.into_iter() {
        if out.len() >= MAX_RESULTS {
            break;
        }
        // The one URL rule (core): only http(s) with a host survive — a
        // `javascript:` or `file:` URL in the answer is dropped, never shown to
        // the model. The stored URL is the trimmed slice.
        let Some(url) = result_url(&raw.url) else {
            continue;
        };
        out.push(SearchResult::capped(
            raw.title.as_deref().unwrap_or_default(),
            url.to_string(),
            raw.snippet.as_deref().unwrap_or_default(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clean JSON array parses into capped results.
    #[test]
    fn a_json_array_parses_into_results() {
        let text = r#"```json
[{"title": "GoPasta — opening hours", "url": "https://gopasta.example/hours", "snippet": "Open until 22:00."}]
```"#;
        let results = parse_results(text).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://gopasta.example/hours");
        assert_eq!(results[0].title, "GoPasta — opening hours");
    }

    /// A sentence around the array is tolerated; a missing array is an error.
    #[test]
    fn fences_and_junk_are_tolerated_or_refused() {
        let wrapped =
            r#"Here you go: [{"title": "t", "url": "https://x.example", "snippet": "s"}] done"#;
        assert_eq!(parse_results(wrapped).unwrap().len(), 1);
        assert!(parse_results("no array here").is_err());
        assert!(parse_results("").is_err());
    }

    /// Results without a URL are dropped, and the list is cut at the cap.
    #[test]
    fn url_less_results_are_dropped_and_the_list_is_capped() {
        let text = r#"[{"title": "t", "url": "", "snippet": "s"}, {"title": "a", "url": "https://1.example", "snippet": ""}, {"title": "b", "url": "https://2.example", "snippet": ""}, {"title": "c", "url": "https://3.example", "snippet": ""}, {"title": "d", "url": "https://4.example", "snippet": ""}, {"title": "e", "url": "https://5.example", "snippet": ""}, {"title": "f", "url": "https://6.example", "snippet": ""}]"#;
        let results = parse_results(text).unwrap();
        assert_eq!(results.len(), MAX_RESULTS);
        assert!(results.iter().all(|r| !r.url.is_empty()));
    }

    /// The argv carries the built-in web search and the hardening, argv only (R3).
    #[test]
    fn the_argv_turns_the_builtin_search_on() {
        let settings = CodexSearchSettings {
            name: "codex".into(),
            binary: "codex".into(),
            model: Some("gpt-5.1-codex".into()),
            timeout_secs: 60,
            work_dir: PathBuf::from("/tmp/codex-search"),
        };
        let backend = CodexSearch {
            settings,
            executor: Arc::new(crate::process::TokioProcessExecutor),
        };
        let argv = backend.argv(
            std::path::Path::new("/work"),
            std::path::Path::new("/answer"),
        );
        assert!(argv.contains(&"web_search=\"live\"".to_string()));
        assert!(argv.contains(&"exec".to_string()));
        assert!(argv.contains(&"--ephemeral".to_string()));
        assert!(argv.contains(&"read-only".to_string()));
        assert!(argv.contains(&"gpt-5.1-codex".to_string()));
        assert_eq!(argv.last().map(String::as_str), Some("-"));
    }

    /// Only http(s) URLs are results — `javascript:`, `file:` and
    /// relative URLs in the answer are dropped, never shown to the model.
    #[test]
    fn only_http_urls_are_results() {
        let text = r#"[
            {"title": "good", "url": "https://ok.example", "snippet": "s"},
            {"title": "script", "url": "javascript:alert(1)", "snippet": "s"},
            {"title": "file", "url": "file:///etc/passwd", "snippet": "s"},
            {"title": "relative", "url": "../etc/passwd", "snippet": "s"}
        ]"#;
        let results = parse_results(text).unwrap();
        assert_eq!(results.len(), 1, "only the http URL survives: {results:?}");
        assert_eq!(results[0].url, "https://ok.example");
    }

    /// The stored URL is the trimmed slice: whitespace around it never reaches
    /// the engine, and the rule is the core's one.
    #[test]
    fn the_stored_url_is_trimmed() {
        let text = r#"[{"title": "t", "url": "  https://ok.example/page  ", "snippet": "s"}]"#;
        let results = parse_results(text).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://ok.example/page");
    }
}
