//! The pricing settings the router prices calls with: manual prices from the
//! configuration and the LiteLLM table read from `kv`.

use std::collections::BTreeMap;
use std::sync::Arc;

use letopis_core::ports::KvStore;
use letopis_core::pricing::ModelPrices;

/// The `kv` key the daily refresh stores the parsed LiteLLM table under.
pub const LITELLM_KV_KEY: &str = "pricing:litellm";

/// What the router needs to price a call. The default has no manual prices and no
/// table, so calls end up local or unpriced.
#[derive(Clone, Default)]
pub struct Pricing {
    /// Manual prices, keyed `<provider>/<model>` (from `[pricing.manual]`).
    pub manual: BTreeMap<String, ModelPrices>,
    /// The store the LiteLLM table is read from; `None` prices without it.
    pub kv: Option<Arc<dyn KvStore>>,
}
