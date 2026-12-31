//! The build steps behind [`super::build_inner`]: one function per adapter and service
//! the composition root wires (split from `build/mod.rs` for R7). Each step builds what
//! it built before, in the same order, and returns the same value.

use std::sync::Arc;

use letopis_config::Config;
use letopis_core::ports::{ChatGateway, Clock, Notifier};
use letopis_core::pricing::ModelPrices;
use letopis_engine::answer::Bayun;
use letopis_engine::attention::AttentionSettings;
use letopis_engine::budget::{BudgetGuard, BudgetSettings};
use letopis_engine::deps::{Deps, Store};
use letopis_engine::dream::{
    DreamModule, GraderModule, KnowledgeModule, PagesModule, SamePersonModule, SummariesModule,
    TidyModule,
};
use letopis_engine::vault_export::ExportVault;
use letopis_fetch::HttpFetcher;
use letopis_llm::{HttpTranscriber, Pricing, Router, TokioProcessExecutor};
use letopis_store::PgStore;
use letopis_vault::DirVaultWriter;

use crate::error::HubError;
use crate::plugins::{HubPluginTools, PluginRegistry};
use crate::pricing::PriceRefresh;
use crate::providers::{budgets, chains, providers};

use super::adapters::{VaultRenderer, search_backend};

/// The monthly budget guard: the router consults it before every cloud call and
/// notes every recorded call; past 80% of the soft number the warning goes to the
/// owner's channel and — when configured — as a push.
pub(super) fn budget_gate(
    config: &Config,
    store: &Arc<dyn Store>,
    clock: &Arc<dyn Clock>,
    chat: &Arc<dyn ChatGateway>,
    notifier: &Option<Arc<dyn Notifier>>,
) -> Arc<BudgetGuard> {
    Arc::new(BudgetGuard::new(
        store.clone(),
        clock.clone(),
        chat.clone(),
        notifier.clone(),
        // Each is a platform's `<platform>:owner` ref, as in the deps.
        crate::home::home_refs(config),
        BudgetSettings {
            monthly_usd: config.budget.monthly_usd,
            hard_cap: config.budget.hard_cap,
            background_reserve: config.budget.background_reserve,
        },
    ))
}

/// The model router: the configured providers, their chains and reasoning budgets,
/// the call log and the clock, with the manual prices and the LiteLLM table the
/// daily refresh stores, and the budget gate over it.
pub(super) fn models(
    config: &Config,
    store: &PgStore,
    clock: &Arc<dyn Clock>,
    budget_gate: Arc<BudgetGuard>,
) -> Result<Arc<Router>, HubError> {
    Ok(Arc::new(
        Router::new(
            providers(config)?,
            chains(config),
            budgets(config),
            Arc::new(store.clone()),
            clock.clone(),
        )?
        .with_pricing(Pricing {
            manual: config
                .pricing
                .manual
                .iter()
                .map(|(key, price)| {
                    (
                        key.clone(),
                        ModelPrices {
                            input_per_mtok: price.input_per_mtok,
                            output_per_mtok: price.output_per_mtok,
                        },
                    )
                })
                .collect(),
            // The router reads the LiteLLM table the daily refresh stores.
            kv: Some(Arc::new(store.clone())),
        })
        .with_budget_gate(budget_gate),
    ))
}

/// The daily LiteLLM price-list refresh job: the download over the one fetcher,
/// the store's kv table and the clock; off with `[pricing] litellm = false`.
pub(super) fn pricing_refresh(
    config: &Config,
    store: &PgStore,
    fetcher: &HttpFetcher,
    clock: &Arc<dyn Clock>,
) -> Arc<PriceRefresh> {
    Arc::new(PriceRefresh::new(
        Arc::new(store.clone()),
        Arc::new(fetcher.clone()),
        config.pricing.litellm_url.clone(),
        config.pricing.litellm,
        clock.clone(),
    ))
}

/// The audio transcriber over `[speech]`: the endpoint, the model, the key and the
/// process executor; the work dir is `<data_dir>/tmp` (rule R3: argv only).
pub(super) fn transcriber(config: &Config) -> Result<HttpTranscriber, HubError> {
    Ok(HttpTranscriber::new(
        config.speech.url.clone(),
        config.speech.model.clone(),
        config
            .speech
            .api_key
            .as_ref()
            .map(|key| key.expose().to_string()),
        Arc::new(TokioProcessExecutor),
        config.general.data_dir.join("tmp"),
    )?)
}

/// The daily asking budget (`[attention]`): the engine cannot depend on
/// `letopis-config`, so the plain numbers are copied here.
pub(super) fn attention(config: &Config) -> AttentionSettings {
    AttentionSettings {
        daily_total: config.attention.daily_total,
        proposal_max: config.attention.proposal_max,
        review_max: config.attention.review_max,
    }
}

/// Bayun: its context tokens, the plugin tools, and the web search backend when
/// `[search]` is configured.
pub(super) fn bayun(
    deps: &Deps,
    config: &Config,
    plugins: Arc<PluginRegistry>,
) -> Result<Arc<Bayun>, HubError> {
    let answer = Bayun::with_tokens(deps.clone(), config.answer.context_tokens)
        .with_plugin_tools(Arc::new(HubPluginTools::standard(plugins)));
    Ok(Arc::new(match search_backend(config)? {
        Some(backend) => answer.with_search(backend),
        None => answer,
    }))
}

/// The vault export handler: the renderer bridge over the engine's ports and the
/// Markdown writer under `[vault] dir`.
pub(super) fn vault_export(config: &Config, deps: &Deps) -> Arc<ExportVault> {
    Arc::new(ExportVault::new(
        deps.clone(),
        Arc::new(VaultRenderer),
        Arc::new(VaultRenderer),
        Arc::new(DirVaultWriter::new(config.vault.dir.clone())),
    ))
}

/// The dream run's modules, in order: tidy first, then the knowledge module, then
/// the project summaries, then the standing pages, then the same-person pairs —
/// proposals, never applied silently. The grader is last and optional: added only
/// when a grader model is configured, so an unconfigured grader never holds the
/// night's watermark (the module also skips itself when unconfigured — the belt to
/// this brace — but leaving it out keeps the night completing and the watermark
/// moving).
pub(super) fn dream_modules(config: &Config) -> Vec<Arc<dyn DreamModule>> {
    let mut modules: Vec<Arc<dyn DreamModule>> = vec![
        Arc::new(TidyModule::new()),
        Arc::new(KnowledgeModule::new()),
        Arc::new(SummariesModule::new()),
        Arc::new(PagesModule::new()),
        Arc::new(SamePersonModule::new()),
    ];
    if !config.roles.grader.is_empty() {
        modules.push(Arc::new(GraderModule::new(true)));
    }
    modules
}
