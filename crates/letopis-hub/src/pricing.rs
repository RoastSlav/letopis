//! The daily LiteLLM price-list refresh: a job that fetches the public
//! price list through the fetch layer's SSRF guard, parses it defensively (R13) and
//! stores the parsed table in `kv` under `pricing:litellm`. A failed fetch keeps the
//! old table. The request sends no user data: a plain GET with the fetch layer's
//! generic headers.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::error::FetchError;
use letopis_core::job::{Job, JobKind};
use letopis_core::ports::{Clock, JobQueue, KvStore};
use letopis_core::pricing::{MAX_TABLE_MODELS, StoredPrices, parse_litellm_prices_capped};
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_fetch::HttpFetcher;
use letopis_llm::LITELLM_KV_KEY;
use letopis_store::PgStore;

use crate::scheduler::daily;

/// The most bytes a price-list body may be: the public list is around a megabyte;
/// the cap keeps a broken or hostile response from eating memory.
const MAX_PRICE_LIST_BYTES: usize = 10 * 1024 * 1024;

/// Whether a price-list refresh should be enqueued at startup: the
/// table is missing, cannot be read, or was fetched a day or more ago. A fresh table
/// needs nothing; the enqueue's unique key keeps it from doubling with the daily job.
#[must_use]
pub fn refresh_needed(stored: Option<&serde_json::Value>, now: Timestamp) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    match serde_json::from_value::<StoredPrices>(stored.clone()) {
        Ok(stored) => match stored
            .fetched_at
            .checked_add(SignedDuration::from_hours(24))
        {
            // A day or more old: refresh. An absurd fetch time counts as stale.
            Ok(expires) => now >= expires,
            Err(_) => true,
        },
        // Malformed: the router cannot read it either; refresh.
        Err(_) => true,
    }
}

/// Queues the startup price-list refresh when the stored table is
/// missing or stale: the daily job's unique key and attempt count (via
/// [`daily`]), so a refresh already queued or run today is not doubled.
pub(crate) async fn queue_startup_refresh(store: &PgStore, clock: &dyn Clock) {
    let stored = store.kv_get(LITELLM_KV_KEY).await.unwrap_or(None);
    let now = clock.now();
    if !refresh_needed(stored.as_ref(), now) {
        return;
    }
    let today = now.to_zoned_datetime(clock.time_zone()).date();
    let job = daily(JobKind::pricing_refresh(), today, now);
    let Some(key) = job.unique_key.as_deref() else {
        return; // [`daily`] always sets a key; defensive.
    };
    if store.seen(key).await.unwrap_or(true) {
        tracing::debug!("the price-list refresh already ran today");
        return;
    }
    match store.enqueue(job).await {
        Ok(Some(_)) => {
            tracing::info!("the price table is missing or stale; a refresh is queued");
        }
        Ok(None) => {} // already queued
        Err(error) => {
            tracing::error!(
                error = %error,
                "could not queue the startup price-list refresh"
            );
        }
    }
}

/// Where the price list comes from: the fetch layer in production, a fake in tests.
#[async_trait]
pub trait PriceListSource: Send + Sync {
    /// The raw bytes of the price list at `url`, guarded and capped.
    ///
    /// # Errors
    ///
    /// A [`FetchError`] describing why the list could not be fetched.
    async fn fetch_price_list(&self, url: &str) -> Result<Vec<u8>, FetchError>;
}

#[async_trait]
impl PriceListSource for HttpFetcher {
    async fn fetch_price_list(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.fetch_raw(url, MAX_PRICE_LIST_BYTES).await
    }
}

/// The `pricing_refresh` job handler: fetches the LiteLLM price list, parses
/// it defensively and stores the table in `kv`. Fetch or parse failures retry (the
/// worker backs off); the stored table is only replaced by a good parse, so a failed
/// fetch keeps the old one. With `[pricing] litellm = false` the job is a no-op
/// (the daily download is opt-out).
pub struct PriceRefresh {
    store: Arc<dyn KvStore>,
    source: Arc<dyn PriceListSource>,
    url: String,
    enabled: bool,
    clock: Arc<dyn Clock>,
    /// The model cap the parse stops at; tests inject a small one.
    max_models: usize,
}

impl PriceRefresh {
    /// A new handler over the store, the list source, the list URL, the opt-out flag
    /// and the clock.
    pub fn new(
        store: Arc<dyn KvStore>,
        source: Arc<dyn PriceListSource>,
        url: String,
        enabled: bool,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            source,
            url,
            enabled,
            clock,
            max_models: MAX_TABLE_MODELS,
        }
    }

    /// Sets the model cap: production uses the default
    /// [`MAX_TABLE_MODELS`]; tests inject a small one to see the cap work.
    #[must_use]
    pub fn with_max_models(mut self, max_models: usize) -> Self {
        self.max_models = max_models;
        self
    }
}

#[async_trait]
impl JobHandler for PriceRefresh {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        if !self.enabled {
            tracing::info!("the price-list refresh is off ([pricing] litellm = false)");
            return Ok(());
        }
        let bytes = self
            .source
            .fetch_price_list(&self.url)
            .await
            .map_err(|error| JobFailure::Retry(format!("the price list: {error}")))?;
        // The list is untrusted data (R13): the parse skips what it cannot use and
        // never fails on a bad entry. A body that is not a JSON object, or one that
        // parses to no models, would replace a good table with nothing: it counts
        // as a failure and the previous table stays. Hitting the model cap drops
        // entries: the table is still stored, and the drop is a warning.
        let parsed = parse_litellm_prices_capped(&bytes, self.max_models);
        if parsed.table.is_empty() {
            return Err(JobFailure::Retry(
                "the price list parsed to no models".into(),
            ));
        }
        if parsed.capped {
            tracing::warn!(
                models = parsed.table.len(),
                cap = self.max_models,
                "the price list hit the model cap; later entries were dropped"
            );
        }
        let stored = StoredPrices {
            fetched_at: self.clock.now(),
            models: parsed.table,
        };
        let value = serde_json::to_value(&stored)
            .map_err(|error| JobFailure::GiveUp(format!("serializing the price table: {error}")))?;
        self.store
            .kv_set(LITELLM_KV_KEY, &value)
            .await
            .map_err(|error| {
                JobFailure::Retry(format!("could not store the price table: {error}"))
            })?;
        tracing::info!(
            models = stored.models.len(),
            "the LiteLLM price list is refreshed"
        );
        Ok(())
    }
}
