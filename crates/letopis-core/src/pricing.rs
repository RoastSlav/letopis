//! Pricing a model call: where a call's cost came from, the LiteLLM
//! price table and the pure lookup that picks the price. Fail-closed: a call that
//! cannot be priced is `unpriced`, never silently free.
//!
//! Prices are linear per million tokens: the LiteLLM file's cached-token prices
//! (`cache_read_input_token_cost` and friends), tiered prices and batch prices are
//! ignored — a call is priced at the plain input/output rate.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::Cost;

mod litellm;
#[cfg(test)]
mod testutil;

pub use litellm::{MAX_TABLE_MODELS, ParsedPrices, StoredPrices, parse_litellm_prices_capped};

/// Where a call's cost came from. The router records it with every call that
/// has usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// The provider reported the cost for the call: OpenRouter's `usage.cost`, or a
    /// subscription CLI saying the call is covered by its subscription.
    ProviderReported,
    /// The provider's own model list price. No provider exposes one today, so this
    /// variant stays unused until one does.
    ProviderList,
    /// The public LiteLLM price list (`model_prices_and_context_window.json`).
    Litellm,
    /// A manual price from `[pricing.manual]` in the configuration.
    Manual,
    /// A local provider: zero cost.
    Local,
    /// Nothing could price the call. Never silently free (fail-closed).
    Unpriced,
}

impl CostSource {
    /// The name used in the database and the configuration.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider_reported",
            Self::ProviderList => "provider_list",
            Self::Litellm => "litellm",
            Self::Manual => "manual",
            Self::Local => "local",
            Self::Unpriced => "unpriced",
        }
    }
}

/// One model's price, in USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPrices {
    /// USD per million input (prompt) tokens.
    pub input_per_mtok: f64,
    /// USD per million output (completion) tokens.
    pub output_per_mtok: f64,
}

/// A parsed price list: model id to its per-million-tokens price.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PriceTable(BTreeMap<String, ModelPrices>);

impl PriceTable {
    /// The prices for `model`, when the table has them.
    #[must_use]
    pub fn get(&self, model: &str) -> Option<&ModelPrices> {
        self.0.get(model)
    }

    /// How many models the table holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the table holds no models.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Everything the price lookup needs for one call.
#[derive(Clone, Copy)]
pub struct PriceCall<'a> {
    /// The provider's configured name (manual prices are keyed `<provider>/<model>`).
    pub provider: &'a str,
    /// Whether the provider is configured `local`.
    pub provider_local: bool,
    /// The model names to try against the tables, in order — see
    /// [`model_candidates`].
    pub models: &'a [&'a str],
    /// The cost the provider reported for the call (`Usage.cost`).
    pub reported: Cost,
    /// Prompt tokens, when the provider reports them.
    pub input_tokens: Option<u32>,
    /// Completion tokens, when the provider reports them.
    pub output_tokens: Option<u32>,
    /// The LiteLLM table, when one was loaded.
    pub litellm: Option<&'a PriceTable>,
    /// Manual prices from `[pricing.manual]`, keyed `<provider>/<model>`.
    pub manual: &'a BTreeMap<String, ModelPrices>,
}

/// The model names to try against the price tables, in order:
/// the model id the provider returned, the configured model id, each as
/// `<provider>/<model>` (the configured name is a table namespace, e.g.
/// `openrouter/anthropic/…`), each as `<kind>/<model>` — the kind form is dropped
/// when the kind is the generic `"openai"` compatibility kind and the provider is not
/// OpenAI's own API, so a Groq-hosted model can't match an `openai/` entry — and
/// each also lowercased. Duplicates are dropped. An empty `configured` (no
/// configured id) or one equal to `returned` adds nothing; an empty `provider` adds
/// no prefixed forms.
#[must_use]
pub fn model_candidates(
    returned: &str,
    configured: &str,
    provider: &str,
    kind: &str,
) -> Vec<String> {
    let mut bases: Vec<&str> = vec![returned];
    if !configured.is_empty() && configured != returned {
        bases.push(configured);
    }
    let mut candidates: Vec<String> = Vec::new();
    for base in &bases {
        push_unique(&mut candidates, base);
    }
    if !provider.is_empty() {
        for base in &bases {
            push_unique(&mut candidates, &format!("{provider}/{base}"));
        }
    }
    // The generic "openai" compatibility kind is not a table namespace unless the
    // provider is OpenAI's own API.
    if kind != "openai" || provider == "openai" {
        for base in &bases {
            push_unique(&mut candidates, &format!("{kind}/{base}"));
        }
    }
    for candidate in candidates.clone() {
        push_unique(&mut candidates, &candidate.to_ascii_lowercase());
    }
    candidates
}

/// Adds `value` to `list` unless it is already there (order kept).
fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|existing| existing == value) {
        list.push(value.to_string());
    }
}

/// The outcome of the lookup: the cost and where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priced {
    /// The cost, or `Cost::Unknown` when nothing could price the call.
    pub cost: Cost,
    /// Where it came from.
    pub source: CostSource,
}

/// Prices one call; the first available source wins:
///
/// 1. the provider-reported cost (`MicroUsd`, or `Subscription` for a CLI provider);
/// 2. the provider's own model list price — no provider exposes one today, so this
///    step is a no-op and [`CostSource::ProviderList`] stays unused;
/// 3. a local provider: zero cost — before any table, so a local model is free even
///    when its name is in LiteLLM;
/// 4. the LiteLLM table, by any of the candidate model names;
/// 5. a manual price, by `<provider>/<candidate model>`.
///
/// Otherwise the call is `unpriced` — never silently free. A table price needs at
/// least one token count; a missing side counts as zero tokens.
#[must_use]
pub fn price_call(input: &PriceCall<'_>) -> Priced {
    match input.reported {
        Cost::MicroUsd(micro) => {
            return Priced {
                // A provider can report a runaway number; the cost column is a
                // BIGINT, so clamp to its top rather than hand the store a row it
                // would refuse.
                cost: Cost::MicroUsd(micro.min(i64::MAX as u64)),
                source: CostSource::ProviderReported,
            };
        }
        Cost::Subscription => {
            return Priced {
                cost: Cost::Subscription,
                source: CostSource::ProviderReported,
            };
        }
        // `Free` is the local placeholder a provider returns, not a price, and
        // `Unknown` is nothing; both fall through.
        Cost::Free | Cost::Unknown => {}
    }
    // A local provider is zero before any table: a local model is
    // free even when its name happens to be in LiteLLM.
    if input.provider_local {
        return Priced {
            cost: Cost::Free,
            source: CostSource::Local,
        };
    }
    for model in input.models {
        if let Some(price) = input.litellm.and_then(|table| table.get(model))
            && let Some(micro) = micro_usd(price, input.input_tokens, input.output_tokens)
        {
            return Priced {
                cost: Cost::MicroUsd(micro),
                source: CostSource::Litellm,
            };
        }
    }
    for model in input.models {
        let manual_key = format!("{}/{}", input.provider, model);
        if let Some(price) = input.manual.get(&manual_key)
            && let Some(micro) = micro_usd(price, input.input_tokens, input.output_tokens)
        {
            return Priced {
                cost: Cost::MicroUsd(micro),
                source: CostSource::Manual,
            };
        }
    }
    Priced {
        cost: Cost::Unknown,
        source: CostSource::Unpriced,
    }
}

/// Everything the pre-call price check needs.
#[derive(Clone, Copy)]
pub struct PriceableCall<'a> {
    /// The provider's configured name (manual prices are keyed `<provider>/<model>`).
    pub provider: &'a str,
    /// Whether the provider is configured `local`: a local provider is always
    /// priced (zero cost), so it is never unpriceable.
    pub provider_local: bool,
    /// Whether the provider reports a cost for every call (OpenRouter's
    /// `usage.cost`, a subscription CLI): such a provider is always priced.
    pub reports_cost: bool,
    /// The model names to try against the tables, in order — see
    /// [`model_candidates`].
    pub models: &'a [&'a str],
    /// The LiteLLM table, when one was loaded.
    pub litellm: Option<&'a PriceTable>,
    /// Manual prices from `[pricing.manual]`, keyed `<provider>/<model>`.
    pub manual: &'a BTreeMap<String, ModelPrices>,
}

/// Whether a call can be priced from what is known before it goes out
/// ("a provider that cannot be priced is not called" while the hard cap
/// is on): a local provider or a cost-reporting one is priced
/// before this check; otherwise a LiteLLM table entry or a manual price for any
/// candidate model name counts as priced. A table entry without a token count
/// would still price nothing once the call answers — the pre-call check is about
/// the sources, not the tokens.
#[must_use]
pub fn priceable(input: &PriceableCall<'_>) -> bool {
    if input.provider_local || input.reports_cost {
        return true;
    }
    input.models.iter().any(|model| {
        input
            .litellm
            .is_some_and(|table| table.get(model).is_some())
            || input
                .manual
                .contains_key(&format!("{}/{}", input.provider, model))
    })
}

/// Micro-USD from a per-million-tokens price and the token counts: tokens × the
/// per-million price is micro-USD directly. `None` when neither side is known
/// (there is nothing to price); a missing side counts as zero tokens. A fraction of
/// a micro-USD rounds up, never down (fail-closed).
fn micro_usd(
    price: &ModelPrices,
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
) -> Option<u64> {
    if input_tokens.is_none() && output_tokens.is_none() {
        return None;
    }
    let input = f64::from(input_tokens.unwrap_or(0));
    let output = f64::from(output_tokens.unwrap_or(0));
    let micro = (input * price.input_per_mtok + output * price.output_per_mtok)
        .max(0.0)
        .ceil();
    // The `model_calls` cost column is a BIGINT: a cost above its top clamps to it
    // instead of being handed to the store, which would refuse the whole row and the
    // call would vanish from the log.
    if micro >= i64::MAX as f64 {
        return Some(i64::MAX as u64);
    }
    Some(micro as u64)
}

#[cfg(test)]
mod tests {
    use super::testutil::table;
    use super::*;

    fn prices(input: f64, output: f64) -> ModelPrices {
        ModelPrices {
            input_per_mtok: input,
            output_per_mtok: output,
        }
    }

    /// One lookup input; the fields a test does not care about stay empty.
    fn call<'a>(
        provider: &'a str,
        models: &'a [&'a str],
        reported: Cost,
        litellm: Option<&'a PriceTable>,
        manual: &'a BTreeMap<String, ModelPrices>,
    ) -> PriceCall<'a> {
        PriceCall {
            provider,
            provider_local: false,
            models,
            reported,
            input_tokens: None,
            output_tokens: None,
            litellm,
            manual,
        }
    }

    /// The pre-call price check: a local or cost-reporting provider
    /// is priced; otherwise a table entry or a manual price for any candidate name
    /// is; nothing is unpriceable.
    #[test]
    fn the_pre_call_price_check() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let mut manual = BTreeMap::new();
        manual.insert("p/m".to_string(), prices(1.0, 1.0));
        let litellm = table(&[("m", prices(2.0, 2.0))]);
        fn input<'a>(
            provider_local: bool,
            reports_cost: bool,
            models: &'a [&'a str],
            litellm: Option<&'a PriceTable>,
            manual: &'a BTreeMap<String, ModelPrices>,
        ) -> PriceableCall<'a> {
            PriceableCall {
                provider: "p",
                provider_local,
                reports_cost,
                models,
                litellm,
                manual,
            }
        }

        // A local provider is priced even with nothing else.
        assert!(priceable(&input(true, false, &["m"], None, &empty)));
        // A cost-reporting provider is priced even with nothing else.
        assert!(priceable(&input(false, true, &["m"], None, &empty)));
        // A table entry for any candidate name is priced.
        assert!(priceable(&input(
            false,
            false,
            &["other", "m"],
            Some(&litellm),
            &empty
        )));
        // A manual price for `<provider>/<candidate>` is priced.
        assert!(priceable(&input(false, false, &["m"], None, &manual)));
        // Nothing: unpriceable — no table entry, no manual price.
        assert!(!priceable(&input(false, false, &["m"], None, &empty)));
        assert!(!priceable(&input(
            false,
            false,
            &["other"],
            Some(&litellm),
            &manual
        )));
    }

    /// The lookup order: provider-reported beats LiteLLM beats manual; a
    /// local provider is zero/local; nothing is unpriced.
    #[test]
    fn the_first_available_source_wins() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let mut manual = BTreeMap::new();
        manual.insert("p/m".to_string(), prices(1.0, 1.0));
        manual.insert("p/only-manual".to_string(), prices(3.0, 3.0));
        let litellm = table(&[("m", prices(2.0, 2.0))]);

        // Reported beats the tables.
        let priced = price_call(&call(
            "p",
            &["m"],
            Cost::MicroUsd(123),
            Some(&litellm),
            &manual,
        ));
        assert_eq!(
            priced,
            Priced {
                cost: Cost::MicroUsd(123),
                source: CostSource::ProviderReported
            }
        );

        // LiteLLM beats manual (both need at least one token count).
        let mut input = call("p", &["m"], Cost::Unknown, Some(&litellm), &manual);
        input.input_tokens = Some(100);
        let priced = price_call(&input);
        assert_eq!(priced.source, CostSource::Litellm);

        // Manual when LiteLLM does not have the model.
        let mut input = call(
            "p",
            &["only-manual"],
            Cost::Unknown,
            Some(&litellm),
            &manual,
        );
        input.input_tokens = Some(100);
        let priced = price_call(&input);
        assert_eq!(priced.source, CostSource::Manual);

        // A subscription passes through as reported.
        let priced = price_call(&call("p", &["m"], Cost::Subscription, None, &empty));
        assert_eq!(
            priced,
            Priced {
                cost: Cost::Subscription,
                source: CostSource::ProviderReported
            }
        );
    }

    /// A runaway reported cost clamps to the BIGINT top instead of
    /// being handed to the store, which would refuse the row and the call would
    /// vanish from the log.
    #[test]
    fn a_runaway_reported_cost_clamps_to_the_bigint_top() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let priced = price_call(&call("p", &["m"], Cost::MicroUsd(u64::MAX), None, &empty));
        assert_eq!(
            priced,
            Priced {
                cost: Cost::MicroUsd(i64::MAX as u64),
                source: CostSource::ProviderReported
            }
        );
    }

    /// A local provider with nothing else is zero with source `local`; the provider's
    /// `Free` placeholder falls through to it.
    #[test]
    fn a_local_provider_is_free_and_local() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let mut input = call("p", &["m"], Cost::Free, None, &empty);
        input.provider_local = true;
        assert_eq!(
            price_call(&input),
            Priced {
                cost: Cost::Free,
                source: CostSource::Local
            }
        );
    }

    /// A local provider is zero before any table — even when the
    /// model's name is in LiteLLM. A reported cost still wins over everything.
    #[test]
    fn local_comes_before_the_tables() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let litellm = table(&[("m", prices(2.5, 10.0))]);

        // Local with tokens and a table entry: still free and local.
        let mut input = call("p", &["m"], Cost::Unknown, Some(&litellm), &empty);
        input.provider_local = true;
        input.input_tokens = Some(1000);
        assert_eq!(
            price_call(&input),
            Priced {
                cost: Cost::Free,
                source: CostSource::Local
            }
        );

        // A reported cost wins over local.
        let mut input = call("p", &["m"], Cost::MicroUsd(42), Some(&litellm), &empty);
        input.provider_local = true;
        assert_eq!(
            price_call(&input),
            Priced {
                cost: Cost::MicroUsd(42),
                source: CostSource::ProviderReported
            }
        );
    }

    /// Nothing prices the call: unknown and unpriced, never silently free.
    #[test]
    fn nothing_is_unpriced_not_free() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        assert_eq!(
            price_call(&call("p", &["m"], Cost::Unknown, None, &empty)),
            Priced {
                cost: Cost::Unknown,
                source: CostSource::Unpriced
            }
        );
    }

    /// Tokens × the per-million price is micro-USD; a missing side counts as zero;
    /// no tokens at all means there is nothing to price, so the tables are skipped.
    #[test]
    fn tokens_price_the_call() {
        let empty: BTreeMap<String, ModelPrices> = BTreeMap::new();
        let litellm = table(&[("m", prices(2.5, 10.0))]);

        let mut input = call("p", &["m"], Cost::Unknown, Some(&litellm), &empty);
        input.input_tokens = Some(1000);
        input.output_tokens = Some(500);
        // 1000 × 2.5 + 500 × 10 = 7500 micro-USD.
        assert_eq!(
            price_call(&input),
            Priced {
                cost: Cost::MicroUsd(7500),
                source: CostSource::Litellm
            }
        );

        // Only the input side known: the output counts as zero.
        let mut input = call("p", &["m"], Cost::Unknown, Some(&litellm), &empty);
        input.input_tokens = Some(1000);
        assert_eq!(
            price_call(&input),
            Priced {
                cost: Cost::MicroUsd(2500),
                source: CostSource::Litellm
            }
        );

        // No tokens at all: the table cannot price it, and it is unpriced.
        let priced = price_call(&call("p", &["m"], Cost::Unknown, Some(&litellm), &empty));
        assert_eq!(priced.source, CostSource::Unpriced);
    }

    /// A cost above the database's BIGINT clamps to its top instead of
    /// overflowing, so the store never refuses the row.
    #[test]
    fn a_huge_cost_clamps_to_the_bigint_top() {
        // 1e15 per Mtok × 10,000 tokens is 1e19 micro-USD, above i64::MAX.
        let price = ModelPrices {
            input_per_mtok: 1e15,
            output_per_mtok: 0.0,
        };
        assert_eq!(micro_usd(&price, Some(10_000), None), Some(i64::MAX as u64));
        // Just below the top passes through unchanged.
        let small = ModelPrices {
            input_per_mtok: 2.5,
            output_per_mtok: 0.0,
        };
        assert_eq!(micro_usd(&small, Some(1000), None), Some(2500));
    }

    /// A fraction of a micro-USD rounds up, never down.
    #[test]
    fn a_sub_micro_call_rounds_up() {
        // 500 × 0.001 = 0.5 micro-USD → 1.
        let cheap = ModelPrices {
            input_per_mtok: 0.001,
            output_per_mtok: 0.0,
        };
        assert_eq!(micro_usd(&cheap, Some(500), None), Some(1));
        // An exact number stays exact.
        let exact = ModelPrices {
            input_per_mtok: 2.5,
            output_per_mtok: 0.0,
        };
        assert_eq!(micro_usd(&exact, Some(1000), None), Some(2500));
    }

    /// The source names are what the database and the configuration use.
    #[test]
    fn source_names() {
        assert_eq!(CostSource::ProviderReported.as_str(), "provider_reported");
        assert_eq!(CostSource::ProviderList.as_str(), "provider_list");
        assert_eq!(CostSource::Litellm.as_str(), "litellm");
        assert_eq!(CostSource::Manual.as_str(), "manual");
        assert_eq!(CostSource::Local.as_str(), "local");
        assert_eq!(CostSource::Unpriced.as_str(), "unpriced");
    }

    /// The candidate names, in order: the returned id, the configured
    /// id, the `<kind>/<model>` forms, and each lowercased; duplicates dropped.
    #[test]
    fn the_candidate_names_come_in_order() {
        // A dated returned id: the configured id and the prefixed forms follow.
        assert_eq!(
            model_candidates("gpt-4o-2024-11-20", "gpt-4o", "openai", "openai"),
            [
                "gpt-4o-2024-11-20",
                "gpt-4o",
                "openai/gpt-4o-2024-11-20",
                "openai/gpt-4o",
            ]
        );
        // Uppercase names gain their lowercase forms; what is already there is not
        // repeated.
        assert_eq!(
            model_candidates("GPT-4o", "gpt-4o", "openai", "openai"),
            ["GPT-4o", "gpt-4o", "openai/GPT-4o", "openai/gpt-4o"]
        );
        // No configured id adds nothing; an empty provider name adds no prefix.
        assert_eq!(model_candidates("m", "", "", "codex"), ["m", "codex/m"]);
    }

    /// The configured provider name is a prefix too, and the generic
    /// `"openai"` compatibility kind is not one unless the provider is OpenAI's own
    /// API.
    #[test]
    fn the_provider_name_is_a_prefix_and_a_groq_kind_is_not() {
        // An OpenRouter-hosted model: the provider name prefixes it.
        assert_eq!(
            model_candidates("anthropic/claude-3.5-sonnet", "", "openrouter", "openai"),
            [
                "anthropic/claude-3.5-sonnet",
                "openrouter/anthropic/claude-3.5-sonnet",
            ]
        );
        // A Groq-hosted model: no `openai/` form, so it cannot match an `openai/`
        // entry.
        assert_eq!(
            model_candidates("gpt-oss-120b", "", "groq", "openai"),
            ["gpt-oss-120b", "groq/gpt-oss-120b"]
        );
        // OpenAI's own API keeps the kind form (it is the same prefix as the
        // provider, so it appears once).
        assert_eq!(
            model_candidates("gpt-4o", "", "openai", "openai"),
            ["gpt-4o", "openai/gpt-4o"]
        );
        // A CLI kind keeps its kind form next to the provider name.
        assert_eq!(
            model_candidates("m", "", "cli", "codex"),
            ["m", "cli/m", "codex/m"]
        );
    }
}
