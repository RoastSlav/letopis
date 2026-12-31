//! The `fetch_page` tool: one URL the model was shown, fetched and rendered as a short
//! tool result (title, description, price, text cut to the cap).

use super::{Tool, ToolCtx, string_arg};
use async_trait::async_trait;
use letopis_core::error::FetchError;
use letopis_core::web_page::Page;
use serde_json::Value;

/// How much of a fetched page's text goes into the tool result.
pub(super) const PAGE_TEXT_CHARS: usize = 2000;

/// Fetches one page: `fetch_page {"url": str}`. Only URLs the model was shown (rule
/// R12) — the user's, one stored on an item, or one a `web_search` returned during this
/// answer; at most [`crate::tools::MAX_FETCHES_PER_ANSWER`] fetches per
/// answer.
#[derive(Debug, Default)]
pub struct FetchPage;

#[async_trait]
impl Tool for FetchPage {
    fn name(&self) -> &str {
        "fetch_page"
    }

    fn describe(&self) -> &str {
        "fetch_page {\"url\": str} — fetch one web page (title, description, price, text); \
         only a URL the user gave, one stored on an item, or one web_search returned in \
         this answer; never a guessed one"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let url = string_arg(args, "url")?;
        {
            let allowed = ctx
                .allowed_urls
                .lock()
                .map_err(|_| "the URL record is broken".to_string())?;
            if !allowed.contains(&url) {
                return Err(
                    "that URL was not shown to you; only fetch a URL the user gave, one stored \
                     on an item, or one web_search returned in this answer, never a guessed one"
                        .to_string(),
                );
            }
        }
        // The budget: checked after the URL, so a refused URL does not
        // use one up.
        {
            let mut left = ctx
                .state
                .fetches_left
                .lock()
                .map_err(|_| "the fetch budget is broken".to_string())?;
            if *left == 0 {
                return Err(
                    "you have used all your fetches for this answer; answer with what you have"
                        .to_string(),
                );
            }
            *left -= 1;
        }
        // The wider pass's prefetches skip a URL this answer
        // already tried.
        ctx.state.remember_url(&url);
        match ctx.deps.fetcher.fetch(&url).await {
            Ok(page) => Ok(render_page(&page)),
            Err(FetchError::Blocked { status }) => Ok(format!(
                "the site blocked loading the page (HTTP {status}). Tell the user plainly \
                 that the site blocked it and invite them to paste the info or a screenshot."
            )),
            Err(e) => Err(format!("could not fetch the page: {e}")),
        }
    }
}

/// A page as the tool result: title, description, price and the text cut to
/// [`PAGE_TEXT_CHARS`] characters (char-safe).
fn render_page(page: &Page) -> String {
    let mut out = String::new();
    if let Some(title) = &page.title {
        out.push_str(&format!("title: {title}\n"));
    }
    if let Some(description) = &page.description {
        out.push_str(&format!("description: {description}\n"));
    }
    if let Some(price) = &page.price {
        out.push_str(&format!(
            "price: {}\n",
            crate::answer::prices::format_price(price)
        ));
    }
    if let Some(text) = &page.text {
        let cut: String = text.trim().chars().take(PAGE_TEXT_CHARS).collect();
        out.push_str(&format!("text: {cut}"));
    }
    if out.is_empty() {
        "the page loaded but had no readable text.".to_string()
    } else {
        out
    }
}
