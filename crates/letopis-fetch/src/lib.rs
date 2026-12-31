//! Page fetching and extraction for the `PageFetcher` port: readable text, JSON-LD, Open
//! Graph, prices; polite retries. The search-API backend: Brave Search
//! and SearXNG for the answer's `web_search` tool.

mod extract;
mod fetcher;
mod guard;
mod search;
mod urls;

pub use extract::extract;
pub use fetcher::{FetchSettings, HttpFetcher};
pub use search::{ApiSearch, ApiSearchKind, ApiSearchSettings};
pub use urls::find_urls;
