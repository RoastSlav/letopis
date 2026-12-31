//! Error types shared across ports.

use crate::{change::RunKind, ids::RunId};
use jiff::Timestamp;
use thiserror::Error;

/// A domain rule was broken (invalid kind/status combination, empty title…).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    /// A value failed validation. The string says which and why.
    #[error("invalid {field}: {reason}")]
    Invalid {
        /// The field or concept that is wrong.
        field: &'static str,
        /// Why, in plain words.
        reason: String,
    },
}

impl DomainError {
    /// Shorthand for [`DomainError::Invalid`].
    pub fn invalid(field: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            field,
            reason: reason.into(),
        }
    }
}

/// A store port failed.
#[derive(Debug, Error)]
pub enum StoreError {
    /// The referenced record does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// The write conflicts with the current state (for example, undoing a change twice).
    #[error("conflict: {0}")]
    Conflict(String),
    /// A change the undo would overwrite: the item changed since the row the undo
    /// reverts or re-applies. Nothing of the undo is written. The
    /// detail may name ids; no titles go in it.
    #[error("changed since: {detail}")]
    Changed {
        /// Why, naming ids only.
        detail: String,
        /// The newest later standing change that blocks, when one names the block.
        later: Option<LaterChange>,
    },
    /// The input broke a domain rule.
    #[error(transparent)]
    Invalid(#[from] DomainError),
    /// The database failed.
    #[error("store backend: {0}")]
    Backend(String),
}

/// The later standing change that blocks an undo: the run, kind and time of
/// the change row that changed the field since the row being undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaterChange {
    /// The run that made it.
    pub run: RunId,
    /// Which step made it.
    pub kind: RunKind,
    /// When it was applied.
    pub at: Timestamp,
}

impl StoreError {
    /// Shorthand for [`StoreError::Changed`] with no later change named.
    pub fn changed(detail: impl Into<String>) -> Self {
        Self::Changed {
            detail: detail.into(),
            later: None,
        }
    }
}

/// A model, embedding or transcription call failed.
#[derive(Debug, Clone, Error)]
pub enum ModelError {
    /// Every provider in the chain was down, out of quota or refused by a sensitivity pin.
    #[error("no model available (tried: {})", tried.join(", "))]
    Unavailable {
        /// Provider names that were tried or skipped, with the reason.
        tried: Vec<String>,
        /// When the earliest provider in the chain may come back, if known.
        retry_at: Option<jiff::Timestamp>,
        /// Whether any provider was down or out of quota with a back-off (may come back).
        backed_off: bool,
    },
    /// The monthly budget refused the call: every cloud provider in the
    /// chain was skipped for the budget and no local model answered. A job waits
    /// and retries; a dream module stops with reason `budget`.
    #[error("budget spent: {detail}")]
    BudgetSpent {
        /// Why — over the cap, or an unmeasurable month.
        detail: String,
    },
    /// The provider answered, but not with something usable.
    #[error("bad model response: {0}")]
    BadResponse(String),
    /// A call failed for another reason (network, timeout…).
    #[error("model call failed: {0}")]
    Call(String),
}

/// Fetching a page failed. Kept small and provider-independent so prompts can say why.
#[derive(Debug, Clone, PartialEq, Eq, Error, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FetchError {
    /// The site refused automated fetching (HTTP 403, 429…).
    #[error("the site blocked loading it (HTTP {status})")]
    Blocked {
        /// The HTTP status.
        status: u16,
    },
    /// HTTP 404 or 410.
    #[error("the page does not exist")]
    NotFound,
    /// The site took too long.
    #[error("the site took too long to answer")]
    Timeout,
    /// Not a web page we can read (a binary file, a login wall…).
    #[error("not a readable page: {reason}")]
    Unsupported {
        /// What was there instead.
        reason: String,
    },
    /// The URL is not allowed (not http/https, a private address…).
    #[error("not allowed: {reason}")]
    NotAllowed {
        /// Why.
        reason: String,
    },
    /// The body was larger than the limit allowed for it.
    #[error("the body was larger than the {limit}-byte limit")]
    TooLarge {
        /// The byte limit.
        limit: usize,
    },
    /// Any other network failure.
    #[error("network error: {message}")]
    Network {
        /// Details.
        message: String,
    },
}

/// A chat or notification call failed.
#[derive(Debug, Error)]
pub enum ChatError {
    /// The platform refused the request (permissions, unknown channel…). Not worth retrying.
    #[error("refused: {0}")]
    Refused(String),
    /// A temporary failure. Worth retrying.
    #[error("temporary failure: {0}")]
    Temporary(String),
}

/// A file store call failed.
#[derive(Debug, Error)]
pub enum FileError {
    /// No file with that hash.
    #[error("file not found: {0}")]
    NotFound(String),
    /// Reading or writing failed.
    #[error("file io: {0}")]
    Io(String),
}

/// A web search failed. The tool reports it to the model as the tool
/// result; the answer then works without the search.
#[derive(Debug, Error)]
pub enum WebSearchError {
    /// The backend could not be reached, refused, or ran out of quota.
    #[error("the search could not be completed: {0}")]
    Unavailable(String),
    /// The backend answered with something unusable.
    #[error("the search reply was not valid: {0}")]
    BadResponse(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shorthand builds the variant with no later change named, and the message
    /// keeps the wording the pages flash.
    #[test]
    fn the_changed_shorthand_names_no_later_change() {
        let err = StoreError::changed("item x is gone");
        let StoreError::Changed { detail, later } = &err else {
            panic!("the shorthand builds Changed");
        };
        assert_eq!(detail.as_str(), "item x is gone");
        assert_eq!(*later, None);
        assert_eq!(err.to_string(), "changed since: item x is gone");
    }
}
