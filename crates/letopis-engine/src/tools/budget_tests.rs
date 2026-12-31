//! The per-answer budgets: the search and fetch limits of one answer.

use super::tests::{ctx, ctx_with};
use super::{FetchPage, ReadPage, Tool, Tools, WebSearchTool};
use async_trait::async_trait;
use letopis_core::error::{FetchError, WebSearchError};
use letopis_core::ids::PageId;
use letopis_core::ports::{SearchBackendKind, SearchResult, WebSearch};
use serde_json::json;
use std::sync::Arc;

/// A fake search backend for the budget tests: records queries, answers with one
/// result.
struct CountingSearch {
    queries: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl WebSearch for CountingSearch {
    fn name(&self) -> &str {
        "counting"
    }
    fn backend(&self) -> SearchBackendKind {
        SearchBackendKind::Api
    }
    async fn search(&self, query: &str) -> Result<Vec<SearchResult>, WebSearchError> {
        self.queries.lock().unwrap().push(query.to_string());
        Ok(vec![SearchResult {
            title: "t".to_string(),
            url: "https://x.example".to_string(),
            snippet: "s".to_string(),
        }])
    }
}

/// At most three searches per answer — the fourth is refused.
#[tokio::test]
async fn web_search_is_limited_to_three_per_answer() {
    let c = ctx(Err(FetchError::NotFound));
    let tool = WebSearchTool::new(Arc::new(CountingSearch {
        queries: std::sync::Mutex::new(Vec::new()),
    }));
    for _ in 0..3 {
        tool.call(&json!({"query": "q"}), &c).await.unwrap();
    }
    let fourth = tool.call(&json!({"query": "q"}), &c).await;
    assert!(fourth.is_err(), "the fourth search is refused: {fourth:?}");
    assert!(fourth.unwrap_err().contains("used all your searches"));
}

/// At most five fetches per answer — the sixth is refused. A refused URL
/// does not use one up.
#[tokio::test]
async fn fetch_page_is_limited_to_five_per_answer() {
    let c = ctx_with(
        Err(FetchError::NotFound),
        vec![],
        vec!["https://a.example", "https://b.example"],
    );
    for url in ["https://a.example", "https://b.example"] {
        for _ in 0..3 {
            // The fetcher fails (NotFound), but the budget is what is under test: a
            // failed fetch still used one up.
            let _ = FetchPage.call(&json!({"url": url}), &c).await;
        }
    }
    // Six attempts above (two allowed URLs × three): the budget of five is spent, so
    // the sixth was already refused and so is this one.
    let after_spending = FetchPage
        .call(&json!({"url": "https://a.example"}), &c)
        .await;
    assert!(
        after_spending.is_err(),
        "the fetch budget is spent: {after_spending:?}"
    );
    assert!(
        after_spending
            .unwrap_err()
            .contains("used all your fetches"),
        "the refusal says why"
    );
    // A URL that was not shown is refused without using a budget slot.
    let not_shown = FetchPage
        .call(&json!({"url": "https://zz.example"}), &c)
        .await;
    assert!(not_shown.is_err());
    assert!(not_shown.unwrap_err().contains("was not shown"));
}

/// With a backend configured, `web_search` joins the registry.
#[test]
fn with_search_registers_the_web_search_tool() {
    let tools = Tools::with_search(Arc::new(CountingSearch {
        queries: std::sync::Mutex::new(Vec::new()),
    }));
    assert!(tools.get("web_search").is_some());
    assert!(tools.get("look_up").is_some());
    let described = tools.describe_all();
    assert!(described.contains("web_search"));
    assert_eq!(described.lines().count(), 9);
}

/// At most three page reads per answer — the fourth is refused. A number outside
/// the index is refused without using a budget slot; a read whose page is gone still
/// used one up, like a failed fetch.
#[tokio::test]
async fn read_page_is_limited_to_three_per_answer() {
    // One page indexed, an id the store does not hold: the page read is refused, but
    // the budget is what is under test — a refused read used one up.
    let mut c = ctx(Err(FetchError::NotFound));
    c.numbered_pages = vec![PageId::new()];
    for _ in 0..3 {
        let _ = ReadPage.call(&json!({"number": 1}), &c).await;
    }
    let fourth = ReadPage.call(&json!({"number": 1}), &c).await;
    assert!(fourth.is_err(), "the fourth read is refused: {fourth:?}");
    assert!(fourth.unwrap_err().contains("used all your page reads"));
    // A number outside the index is refused without using a budget slot.
    let mut fresh = ctx(Err(FetchError::NotFound));
    fresh.numbered_pages = vec![PageId::new()];
    let out_of_range = ReadPage.call(&json!({"number": 5}), &fresh).await;
    assert!(out_of_range.is_err());
    assert!(out_of_range.unwrap_err().contains("not in the index"));
    // The refusal did not use a slot: the read still reaches the page lookup.
    let still_valid = ReadPage.call(&json!({"number": 1}), &fresh).await;
    assert!(
        still_valid.unwrap_err().contains("that page is gone"),
        "the budget was intact"
    );
}
