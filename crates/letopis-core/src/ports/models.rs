//! Model ports, implemented by `letopis-llm` (and scripted by the testkit).

use crate::error::ModelError;
use crate::error::StoreError;
use crate::model::{ModelCall, ModelRequest, ModelResponse, ProviderStatus, TranscribeHint};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Model calls by role, through the router.
#[async_trait]
pub trait Models: Send + Sync {
    /// One turn for the request's role, trying the role's provider chain in order.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError>;
    /// The state of every configured provider.
    async fn status(&self) -> Vec<ProviderStatus>;
}

/// Text embeddings.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// The model's name, stored with every vector.
    fn model(&self) -> &str;
    /// One vector per text, in order.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError>;
}

/// Speech-to-text.
#[async_trait]
pub trait Transcriber: Send + Sync {
    /// The transcript of an audio file.
    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        hint: &TranscribeHint,
    ) -> Result<String, ModelError>;
}

/// Where the router records every attempt (implemented by the store).
#[async_trait]
pub trait ModelCallLog: Send + Sync {
    /// Stores one attempt.
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError>;
}

/// What the recorded model calls have cost since a moment (`/status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSpend {
    /// Micro-USD spent on priced calls (`cost_kind = 'micro_usd'`).
    pub micro_usd: u64,
    /// Calls that answered but nothing could price (`ok = true`,
    /// `cost_source = 'unpriced'`). These are the ones that make the month
    /// unmeasurable (says unpriced *responses*).
    pub unpriced: u64,
    /// Calls that reached the provider but failed with no price
    /// (`ok = false`, `cost_source = 'unpriced'`). `/status` shows them
    /// separately ("2 unpriced calls, 1 failed attempt"); they do not make
    /// the month unmeasurable.
    pub failed_unpriced: u64,
}

/// One day of calls for one role, provider and model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRow {
    /// The local day the calls fell in, in the zone the read asked for.
    pub day: jiff::civil::Date,
    /// `Role::as_str` of the stored role.
    pub role: String,
    /// The provider's configured name.
    pub provider: String,
    /// The model id.
    pub model: String,
    /// How many calls were made.
    pub calls: u64,
    /// How many of them failed (`ok = false`).
    pub failed: u64,
    /// The sum of the known input token counts; a call with no count adds 0.
    pub input_tokens: u64,
    /// The sum of the known output token counts.
    pub output_tokens: u64,
    /// The micro-USD of the priced calls, clamped like [`CallSpend::micro_usd`].
    pub micro_usd: u64,
    /// How many calls were covered by a subscription.
    pub subscription_calls: u64,
    /// How many answered calls nothing could price.
    pub unpriced_calls: u64,
}

/// Spend over the recorded model calls (implemented by the store).
#[async_trait]
pub trait ModelCallStats: Send + Sync {
    /// The spend and the unpriced count of the calls at or after `since`.
    async fn call_spend(&self, since: jiff::Timestamp) -> Result<CallSpend, StoreError>;
    /// The calls in the half-open window `[since, until)`, grouped by local day (in
    /// `tz`), role, provider and model: one row per group, newest day first, then by
    /// role, provider and model in byte order. A zone with no IANA name groups as
    /// UTC.
    async fn usage(
        &self,
        since: jiff::Timestamp,
        until: jiff::Timestamp,
        tz: &jiff::tz::TimeZone,
    ) -> Result<Vec<UsageRow>, StoreError>;
}
