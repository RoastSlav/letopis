//! Fetched web pages.

use crate::error::FetchError;
use serde::{Deserialize, Serialize};

/// Most characters of readable text kept from a page.
pub const MAX_PAGE_TEXT_CHARS: usize = 4000;

/// A price found on a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    /// The amount as the page writes it ("79.00").
    pub amount: String,
    /// ISO currency code, when the page gives one.
    pub currency: Option<String>,
}

/// What a page says, extracted for the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// The URL that was asked for.
    pub url: String,
    /// The URL after redirects.
    pub final_url: String,
    /// Title (Open Graph, JSON-LD or `<title>`).
    pub title: Option<String>,
    /// Description (Open Graph, meta or JSON-LD).
    pub description: Option<String>,
    /// Site name.
    pub site: Option<String>,
    /// A price, when the page is a product or listing.
    pub price: Option<Price>,
    /// The brand, for products.
    pub brand: Option<String>,
    /// Product specifications as `name: value` pairs joined with `; ` (at most 800 chars).
    pub specs: Option<String>,
    /// Readable text, at most [`MAX_PAGE_TEXT_CHARS`].
    pub text: Option<String>,
}

/// The outcome of fetching one link, as stored on the capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum LinkPage {
    /// The page was read.
    Fetched(Page),
    /// It could not be read; prompts must say so instead of inventing details.
    Failed {
        /// The URL.
        url: String,
        /// Why.
        error: FetchError,
    },
}

impl LinkPage {
    /// The URL this result is about.
    pub fn url(&self) -> &str {
        match self {
            Self::Fetched(p) => &p.url,
            Self::Failed { url, .. } => url,
        }
    }
}
