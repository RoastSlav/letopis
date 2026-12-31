//! The tool registry (ARCHITECTURE.md §8): the tools Bayun can call while answering.
//! A tool is registered by name with a one-line description for the prompt and a JSON
//! handler. The registered tools are `look_up` (knowledge search, with its `since`/`until`
//! time window), `look_up_history` (the saved browsing, files and chat exports),
//! `fetch_page` (one URL), `show_images` (the user's own images), `expand` (the original
//! message), `read_page` (a standing page from the PAGES index), `fetch_links` (the shown
//! items' links, by number) and `calculate` (one arithmetic expression); `web_search` (the
//! web) joins when a backend is configured.
//!
//! The model only ever sees numbers, never ids or paths (rule R12): image numbers map
//! back through [`ToolCtx::numbered_images`], and `fetch_page` only fetches URLs the
//! model was shown ([`ToolCtx::allowed_urls`]) — which includes the URLs a `web_search`
//! returned during the same answer.

#[cfg(test)]
mod budget_tests;
mod calculate;
mod expand;
mod fetch_links;
mod fetch_page;
mod look_up;
mod look_up_history;
mod plugin;
#[cfg(test)]
mod plugin_tests;
mod read_page;
#[cfg(test)]
mod sensitivity_tests;
mod show_images;
#[cfg(test)]
mod tests;
mod web_search;
pub(crate) mod window;

pub use calculate::Calculate;
pub use expand::Expand;
pub use fetch_links::FetchLinks;
pub use fetch_page::FetchPage;
pub use look_up::LookUp;
pub use look_up_history::LookUpHistory;
pub use plugin::PluginTool;
pub use read_page::ReadPage;
pub use show_images::ShowImages;
pub use web_search::WebSearchTool;

use crate::deps::Deps;
use async_trait::async_trait;
use letopis_core::ids::{CaptureId, ItemId, PageId};
use letopis_core::item::Sensitivity;
use letopis_core::ports::WebSearch;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The most `web_search` calls one answer may make.
pub const MAX_SEARCHES_PER_ANSWER: usize = 3;
/// The most `fetch_page` calls one answer may make.
pub const MAX_FETCHES_PER_ANSWER: usize = 5;
/// The most `read_page` calls one answer may make: budgeted like the others.
pub const MAX_PAGES_PER_ANSWER: usize = 3;

/// The per-answer state the tools share: the budgets and the user's own
/// words. Built fresh for one answer, like [`ToolCtx`].
pub struct AnswerState {
    /// The searches left, of at most [`MAX_SEARCHES_PER_ANSWER`].
    pub searches_left: Mutex<usize>,
    /// The fetches left, of at most [`MAX_FETCHES_PER_ANSWER`] — one total for the
    /// answer: the engine's price and all-links prefetches and the
    /// `fetch_page` tool all draw from it.
    pub fetches_left: Mutex<usize>,
    /// The page reads left, of at most [`MAX_PAGES_PER_ANSWER`]: the `read_page`
    /// tool draws from it.
    pub pages_left: Mutex<usize>,
    /// The user's own words — the raw message: a `Sensitive` answer's
    /// search goes out with these alone, never the model's query, which may mix in
    /// local item text.
    pub user_words: String,
    /// The URLs this answer already fetched or tried: the wider
    /// pass's prefetches skip them, so one URL is never fetched twice.
    tried_urls: Mutex<Vec<String>>,
}

impl AnswerState {
    /// The state for one answer: full budgets and the user's raw words.
    pub fn new(user_words: impl Into<String>) -> Self {
        Self {
            searches_left: Mutex::new(MAX_SEARCHES_PER_ANSWER),
            fetches_left: Mutex::new(MAX_FETCHES_PER_ANSWER),
            pages_left: Mutex::new(MAX_PAGES_PER_ANSWER),
            user_words: user_words.into(),
            tried_urls: Mutex::new(Vec::new()),
        }
    }

    /// Takes one fetch from the shared per-answer budget; `false` when none is left.
    pub fn take_fetch(&self) -> bool {
        let mut left = self.fetches_left.lock().unwrap_or_else(|p| p.into_inner());
        if *left == 0 {
            return false;
        }
        *left -= 1;
        true
    }

    /// Whether this answer already fetched or tried `url` (the
    /// wider pass must not fetch it again).
    pub fn has_tried(&self, url: &str) -> bool {
        self.tried_urls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|known| known == url)
    }

    /// Records `url` as fetched or tried by this answer.
    pub fn remember_url(&self, url: &str) {
        self.tried_urls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(url.to_string());
    }
}

/// What a tool can reach while it runs: the ports, the images it may show and the URLs
/// the model was shown. Built fresh for one answer; [`ToolCtx::shown`] collects what
/// `show_images` picked, [`ToolCtx::sensitivity`] what the tools pull in, and
/// [`ToolCtx::allowed_urls`] grows with the URLs a `web_search` returns.
pub struct ToolCtx {
    /// The ports every engine service takes.
    pub deps: Deps,
    /// The images that can be shown, by number (position + 1), with the sensitivity of
    /// the capture they came from.
    pub numbered_images: Vec<ToolImage>,
    /// The URLs the model was shown (rule R12): `fetch_page` only fetches these. A
    /// `web_search` result's URL joins the list during the answer.
    pub allowed_urls: Mutex<Vec<String>>,
    /// The sensitivity of the answer so far: starts at the context's strictest and
    /// is raised when a tool pulls in stricter data. Every request of the loop reads it.
    pub sensitivity: Mutex<Sensitivity>,
    /// The image numbers chosen through `show_images`, in order, without repeats.
    pub shown: Mutex<Vec<usize>>,
    /// The per-answer state the tools share: budgets and the user's own
    /// words.
    pub state: AnswerState,
    /// The numbered knowledge items in the order shown: `expand` reads
    /// the original message behind the item at position `number - 1` (rule R12: the
    /// model sees numbers, never ids).
    pub numbered_items: Mutex<Vec<ItemId>>,
    /// The PAGES index in the order shown: `read_page` reads the page at
    /// position `number - 1` (rule R12: the model sees numbers, never ids).
    pub numbered_pages: Vec<PageId>,
    /// The capture being answered: the runs the tools store — the
    /// prices `fetch_links` finds — are logged against it, like the price prefetch
    /// did. `None` outside an answer.
    pub capture: Option<CaptureId>,
}

/// One image a tool may show or record, with the sensitivity of the capture it came
/// from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolImage {
    /// The image's SHA-256.
    pub sha256: String,
    /// The strictest sensitivity of the captures the image came from.
    pub sensitivity: Sensitivity,
}

/// Raises the answer's sensitivity to the strictest of `what`.
pub(super) fn raise(ctx: &ToolCtx, what: Sensitivity) {
    ctx.raise(what);
}

impl ToolCtx {
    /// Raises the answer's sensitivity to the strictest of `what`: text from a
    /// `Sensitive` item must never reach a later cloud request. A poisoned lock keeps the
    /// value it held, so a raised sensitivity survives a tool that panicked.
    pub fn raise(&self, what: Sensitivity) {
        let mut current = self
            .sensitivity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = current.stricter(what);
    }
}

/// One tool Bayun can call while answering (ARCHITECTURE.md §8).
#[async_trait]
pub trait Tool: Send + Sync {
    /// Its name, the one the model writes in its reply.
    fn name(&self) -> &str;
    /// One line for the prompt: what it does and its JSON arguments.
    fn describe(&self) -> &str;
    /// Runs the tool with the model's arguments; `Err` is a message for the model.
    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String>;
}

/// The registered tools, by name.
#[derive(Default)]
pub struct Tools {
    by_name: BTreeMap<String, Arc<dyn Tool>>,
}

impl Tools {
    /// The standard tools: `look_up`, `look_up_history`, `fetch_page`, `show_images`,
    /// `expand`, `read_page`, `fetch_links` and `calculate`.
    #[must_use]
    pub fn standard() -> Self {
        let mut tools = Self::default();
        tools.register(Arc::new(LookUp));
        tools.register(Arc::new(LookUpHistory));
        tools.register(Arc::new(FetchPage));
        tools.register(Arc::new(ShowImages));
        tools.register(Arc::new(Expand));
        tools.register(Arc::new(ReadPage));
        tools.register(Arc::new(FetchLinks));
        tools.register(Arc::new(Calculate));
        tools
    }

    /// The standard tools plus `web_search`, for the configured backend.
    #[must_use]
    pub fn with_search(backend: Arc<dyn WebSearch>) -> Self {
        let mut tools = Self::standard();
        tools.register(Arc::new(WebSearchTool::new(backend)));
        tools
    }

    /// Registers a tool; a tool with the same name replaces the earlier one.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.by_name.insert(tool.name().to_string(), tool);
    }

    /// Registers a tool unless one of that name exists; false (and a warning) when it does.
    pub fn register_new(&mut self, tool: Arc<dyn Tool>) -> bool {
        if self.by_name.contains_key(tool.name()) {
            tracing::warn!(
                tool = tool.name(),
                "a tool of that name exists; not replaced"
            );
            return false;
        }
        self.register(tool);
        true
    }

    /// One line per registered tool, in name order, for the prompt.
    #[must_use]
    pub fn describe_all(&self) -> String {
        self.by_name
            .values()
            .map(|tool| tool.describe())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The tool registered under `name`, when there is one.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.by_name.get(name).cloned()
    }
}

/// A required non-empty string argument, trimmed.
pub(super) fn string_arg(args: &Value, name: &str) -> Result<String, String> {
    let value = args
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("\"{name}\" must be a string"))?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("\"{name}\" must not be empty"));
    }
    Ok(value.to_string())
}
