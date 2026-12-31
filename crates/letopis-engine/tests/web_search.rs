//! The answer can search the web: a `web_search` tool with a fake
//! backend, the privacy rule, the limits, the search logged like a model call,
//! and the honest "I can't search" when no backend is configured.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use common::fakes::RecordingFetcher;
use letopis_core::error::WebSearchError;
use letopis_core::item::Sensitivity;
use letopis_core::model::Role;
use letopis_core::ports::{SearchBackendKind, SearchResult, WebSearch};
use letopis_core::web_page::Page;
use letopis_engine::answer::Bayun;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A fake search backend: records every query it was sent and answers with fixed
/// results.
struct FakeSearch {
    kind: SearchBackendKind,
    queries: Mutex<Vec<String>>,
    results: Vec<SearchResult>,
}

impl FakeSearch {
    fn new(kind: SearchBackendKind, results: Vec<SearchResult>) -> Arc<Self> {
        Arc::new(Self {
            kind,
            queries: Mutex::new(Vec::new()),
            results,
        })
    }

    /// The queries sent so far, in order.
    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

#[async_trait]
impl WebSearch for FakeSearch {
    fn name(&self) -> &str {
        "fake-search"
    }

    fn backend(&self) -> SearchBackendKind {
        self.kind
    }

    async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebSearchError> {
        self.queries.lock().unwrap().push(query.to_string());
        Ok(self.results.clone())
    }
}

/// The page the recording fetcher answers with.
fn template_page() -> Page {
    Page {
        url: String::new(),
        final_url: String::new(),
        title: Some("GoPasta — opening hours".to_string()),
        description: None,
        site: None,
        price: None,
        brand: None,
        specs: None,
        text: Some("GoPasta is open until 22:00.".to_string()),
    }
}

/// The GoPasta-style question: search called, the result fetched, the answer cites the
/// result's link — which survives the URL rule because `web_search` showed it.
#[tokio::test]
async fn a_search_result_can_be_fetched_and_cited() {
    let tb = Testbed::new();
    let fetcher = Arc::new(RecordingFetcher::new(template_page()));
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    let backend = FakeSearch::new(
        SearchBackendKind::Api,
        vec![SearchResult {
            title: "GoPasta — opening hours".to_string(),
            url: "https://gopasta.example/hours".to_string(),
            snippet: "Open until 22:00 every day.".to_string(),
        }],
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "web_search", "args": {"query": "GoPasta opening hours"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_page", "args": {"url": "https://gopasta.example/hours"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({
            "answer": "GoPasta closes at 22:00, per https://gopasta.example/hours",
            "show": []
        }),
    );
    let id = tb.save_enriched_capture("when does GoPasta close?").await;

    let answer = Bayun::new(deps)
        .with_search(backend.clone())
        .answer_full(&tb.load(id).await, "when does GoPasta close?")
        .await
        .unwrap();

    assert_eq!(
        backend.queries(),
        vec!["GoPasta opening hours".to_string()],
        "the search ran with the model's query"
    );
    assert_eq!(
        fetcher.urls(),
        vec!["https://gopasta.example/hours".to_string()],
        "the result's URL was fetched"
    );
    assert!(
        answer.text.contains("https://gopasta.example/hours"),
        "the answer cites the result's link: {}",
        answer.text
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 3);
    assert!(
        requests[1].user.contains("TOOL RESULT (web_search)"),
        "the search result reached the model: {}",
        requests[1].user
    );
    assert!(
        requests[2].user.contains("TOOL RESULT (fetch_page)"),
        "the fetched page reached the model: {}",
        requests[2].user
    );
    // The search is logged like a model call.
    let calls = tb.store.model_calls();
    assert!(
        calls
            .iter()
            .any(|call| call.role == Role::Search && call.provider == "fake-search" && call.ok),
        "the search was recorded like a model call: {calls:?}"
    );
}

/// Privacy: a `Sensitive` answer does not use a provider (cloud) search at all —
/// the tool refuses and the backend is never called.
#[tokio::test]
async fn a_sensitive_answer_does_not_use_provider_search() {
    let tb = Testbed::new();
    let backend = FakeSearch::new(
        SearchBackendKind::Provider,
        vec![SearchResult {
            title: "t".to_string(),
            url: "https://x.example".to_string(),
            snippet: "s".to_string(),
        }],
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "web_search", "args": {"query": "the secret local thing"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "I can't search for that.", "show": []}),
    );
    let id = tb
        .save_capture_with("what is the secret local thing?", Sensitivity::Sensitive)
        .await;

    Bayun::new(tb.deps())
        .with_search(backend.clone())
        .answer_full(&tb.load(id).await, "what is the secret local thing?")
        .await
        .unwrap();

    assert!(
        backend.queries().is_empty(),
        "the provider search was never called: {:?}",
        backend.queries()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1].user.contains("sensitive"),
        "the model was told why: {}",
        requests[1].user
    );
}

/// Privacy: an API search for a `Sensitive` answer goes out with the user's own
/// words alone — never the model's query, which may mix in local item text.
#[tokio::test]
async fn a_sensitive_api_search_sends_only_the_users_own_words() {
    let tb = Testbed::new();
    let backend = FakeSearch::new(
        SearchBackendKind::Api,
        vec![SearchResult {
            title: "garage doors".to_string(),
            url: "https://x.example/garage".to_string(),
            snippet: "s".to_string(),
        }],
    );
    // The model's query mixes in the local item's text; the search must not carry it.
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "web_search", "args": {"query": "garage code 4321 secret"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Done.", "show": []}));
    let id = tb
        .save_capture_with("how do I open the garage?", Sensitivity::Sensitive)
        .await;

    Bayun::new(tb.deps())
        .with_search(backend.clone())
        .answer_full(&tb.load(id).await, "how do I open the garage?")
        .await
        .unwrap();

    assert_eq!(
        backend.queries(),
        vec!["how do I open the garage?".to_string()],
        "only the user's own words went out"
    );
}
