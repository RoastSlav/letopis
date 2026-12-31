//! The `Provider` trait the router chains, and why one provider failed.

use letopis_core::model::{ModelRequest, ModelResponse, Usage};

/// Why one provider failed. The router uses this to decide whether to back off.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// Connection refused, DNS failure, or a 5xx.
    #[error("unreachable: {0}")]
    Unreachable(String),
    /// The call took longer than its budget allowed.
    #[error("timed out")]
    Timeout,
    /// HTTP 429, or a usage limit for CLIs.
    #[error(
        "out of quota{}",
        retry_after_secs
            .map_or_else(String::new, |secs| format!(" (try again in {secs}s)"))
    )]
    OutOfQuota {
        /// When the provider says to try again, in seconds, if it said.
        retry_after_secs: Option<u64>,
    },
    /// A 4xx other than 429: bad request, bad key.
    #[error("refused: {0}")]
    Refused(String),
    /// Unparseable body, empty text.
    #[error("bad response: {0}")]
    BadResponse(String),
    /// The answer was cut off at the output limit (`finish_reason: "length"`): the text
    /// is partial, and reasoning counts against the same limit, so the answer may be
    /// cut mid-sentence or missing entirely. The usage and the model the provider named
    /// travel with it: the tokens were spent and the reported cost must reach the month's
    /// budget total even though the answer never arrived. The router treats it like a
    /// reasoning timeout: no back-off, the plain fallback the caller tries next still
    /// reaches the provider.
    #[error("cut off at the output limit")]
    CutOff {
        /// The model the provider answered with: its `model` field, or the configured
        /// one when the body does not name it.
        model: String,
        /// The tokens the cut-off answer spent, with the cost the provider reported.
        usage: Usage,
    },
}

/// How much reasoning one attempt may spend (one attempt, then the plain fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReasoningBudget {
    /// The most output tokens the attempt may use.
    pub max_output_tokens: u32,
    /// The attempt is cut after this many seconds.
    pub timeout_secs: u64,
}

/// The kind of a provider: the configuration's `kind`. Used in model-name lookups
/// (`<kind>/<model>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Any OpenAI-compatible HTTP API.
    OpenAi,
    /// A CLI on a subscription.
    Codex,
}

impl ProviderKind {
    /// The name used in lookups and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Codex => "codex",
        }
    }
}

/// One model backend. The router chains providers per role and falls through on errors.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    /// The configured name, recorded with every call.
    fn name(&self) -> &str;
    /// The configured model id, when the provider has one. A fallback for the price
    /// lookup when the response names a dated or aliased model. The
    /// default is empty: no configured-id fallback.
    fn model(&self) -> &str {
        ""
    }
    /// The provider's kind. The default is the OpenAI-compatible
    /// kind, which is what most providers are.
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }
    /// Free of charge (budget, cost and pricing); says nothing about sensitive data.
    fn is_local(&self) -> bool;
    /// Whether the user allows `Sensitive` requests to reach this provider.
    fn trusted(&self) -> bool;
    /// Whether the provider reports a cost for every call (OpenRouter's
    /// `usage.cost`, a subscription CLI): such a provider is always priced, so
    /// while the hard cap is on the router never skips it as unpriceable
    /// ("a provider that cannot be priced is not called").
    /// The default is `false`.
    fn reports_cost(&self) -> bool {
        false
    }
    /// Whether it can look at images.
    fn supports_images(&self) -> bool;
    /// Whether it can rerank documents. The default is `false`: the
    /// router skips a provider that cannot for a rerank request, the same way it
    /// skips one without image support for an image request.
    fn supports_rerank(&self) -> bool {
        false
    }
    /// One turn. `budget` when the request allows reasoning (one attempt, no retries).
    async fn complete(
        &self,
        req: &ModelRequest,
        budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError>;
}
