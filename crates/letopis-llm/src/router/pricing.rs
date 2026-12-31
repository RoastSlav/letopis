//! Pricing a call: where the cost comes from — the provider's report, the LiteLLM
//! table from `kv` (cached), a manual price or "local".

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use letopis_core::{
    model::Usage,
    pricing::{
        PriceCall, PriceTable, PriceableCall, Priced, StoredPrices, model_candidates, price_call,
        priceable,
    },
};

use crate::pricing::LITELLM_KV_KEY;
use crate::provider::Provider;

use super::Router;

/// How long the router keeps the parsed LiteLLM table before reading `kv` again: the
/// daily refresh replaces it at most once a day, so a five minute window keeps the
/// reads down without going stale.
const TABLE_CACHE_TTL: SignedDuration = SignedDuration::from_secs(300);

/// The cached LiteLLM table, keyed on its `fetched_at`: the entry is replaced when the
/// refresh writes a newer one. The table sits behind an `Arc`: handing it to the lookup
/// clones a pointer, not the table.
pub(super) struct TableCache {
    /// When the table was fetched (its identity).
    fetched_at: Timestamp,
    /// When `kv` was last read for this entry.
    read_at: Timestamp,
    /// The parsed table.
    table: Arc<PriceTable>,
}

impl Router {
    /// The price for one call: the provider's report first, then the LiteLLM
    /// table from `kv`, then a manual price, then "local"; otherwise the call is
    /// unpriced. `model` is the model the provider answered with — for an answered
    /// call the returned id, for a cut-off reply the one it named — and
    /// `usage` the tokens it spent. The model names tried are that id, the configured
    /// id, their `<provider>/<model>` and `<kind>/<model>` forms, and lowercased
    /// variants.
    pub(super) async fn price(
        &self,
        provider: &Arc<dyn Provider>,
        model: &str,
        usage: &Usage,
    ) -> Priced {
        let candidates = model_candidates(
            model,
            provider.model(),
            provider.name(),
            provider.kind().as_str(),
        );
        let names: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let litellm = self.litellm_table().await;
        price_call(&PriceCall {
            provider: provider.name(),
            provider_local: provider.is_local(),
            models: &names,
            reported: usage.cost,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            litellm: litellm.as_deref(),
            manual: &self.pricing.manual,
        })
    }

    /// Whether a call to this provider's model can be priced before it goes out
    /// ("a provider that cannot be priced is not called" while
    /// the hard cap is on): a local or cost-reporting provider is always priced;
    /// otherwise a LiteLLM table entry or a manual price for any candidate model
    /// name is. The candidate names are the configured model id and its forms —
    /// the returned id is not known yet, so a dated variant the table knows only
    /// by that name would still end up unpriced, which the unmeasurable rule then
    /// catches. A cloud provider with no configured model has nothing to look up:
    /// it is unpriceable.
    pub(super) async fn priceable(&self, provider: &Arc<dyn Provider>) -> bool {
        // A local or cost-reporting provider is always priced, whatever the tables.
        if provider.is_local() || provider.reports_cost() {
            return true;
        }
        let model = provider.model();
        if model.is_empty() {
            return false;
        }
        let candidates = model_candidates(model, model, provider.name(), provider.kind().as_str());
        let names: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let litellm = self.litellm_table().await;
        priceable(&PriceableCall {
            provider: provider.name(),
            provider_local: provider.is_local(),
            reports_cost: provider.reports_cost(),
            models: &names,
            litellm: litellm.as_deref(),
            manual: &self.pricing.manual,
        })
    }

    /// The LiteLLM table from `kv`, cached for [`TABLE_CACHE_TTL`] and keyed
    /// on its `fetched_at`: `kv` is read at most every five minutes.
    /// The table is behind an `Arc`, so every call clones a pointer.
    /// A missing or broken value is a warning, not a failure: the call is then priced
    /// without the table and ends up manual, local or unpriced.
    pub(super) async fn litellm_table(&self) -> Option<Arc<PriceTable>> {
        let kv = self.pricing.kv.as_ref()?;
        let now = self.clock.now();
        // A fresh entry needs no read.
        if let Some(cached) = self.table_cache.lock().await.as_ref()
            && cached
                .read_at
                .checked_add(TABLE_CACHE_TTL)
                .is_ok_and(|until| until > now)
        {
            return Some(Arc::clone(&cached.table));
        }
        let value = match kv.kv_get(LITELLM_KV_KEY).await {
            Ok(Some(value)) => value,
            Ok(None) => {
                // The table is gone (or never was): a stale entry would price calls
                // from a list that no longer exists.
                self.table_cache.lock().await.take();
                return None;
            }
            Err(error) => {
                tracing::warn!(error = %error, "could not read the LiteLLM price table");
                // A store blip keeps the cached table until the next attempt.
                return self
                    .table_cache
                    .lock()
                    .await
                    .as_ref()
                    .map(|cached| Arc::clone(&cached.table));
            }
        };
        let stored = match serde_json::from_value::<StoredPrices>(value) {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(error = %error, "the stored LiteLLM price table is malformed");
                return self
                    .table_cache
                    .lock()
                    .await
                    .as_ref()
                    .map(|cached| Arc::clone(&cached.table));
            }
        };
        // The cache is keyed on the fetch time: a newer `fetched_at` replaces the
        // entry; the same one keeps its table and only refreshes the read deadline.
        let mut cache = self.table_cache.lock().await;
        let table = match cache.as_ref() {
            Some(cached) if cached.fetched_at == stored.fetched_at => Arc::clone(&cached.table),
            _ => Arc::new(stored.models),
        };
        *cache = Some(TableCache {
            fetched_at: stored.fetched_at,
            read_at: now,
            table: Arc::clone(&table),
        });
        Some(table)
    }
}
