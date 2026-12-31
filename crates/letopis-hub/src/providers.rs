//! The model-side adapter builders: one [`Provider`] per config block, the
//! role → provider chains and the reasoning budgets.

use std::collections::HashMap;
use std::sync::Arc;

use letopis_config::{Config, Provider as ConfigProvider, ReasoningStyle as ConfigReasoning};
use letopis_core::model::Role;
use letopis_llm::{
    CodexProvider, CodexSettings, OpenAiProvider, OpenAiSettings, Provider, ReasoningBudget,
    ReasoningStyle, TokioProcessExecutor,
};

use crate::error::HubError;

/// One [`Provider`] per `[providers.<name>]` block: OpenAI-compatible HTTP, or the Codex
/// CLI with its per-call folders under `<data_dir>/codex`.
pub(crate) fn providers(config: &Config) -> Result<Vec<Arc<dyn Provider>>, HubError> {
    let mut out: Vec<Arc<dyn Provider>> = Vec::with_capacity(config.providers.len());
    for (name, provider) in &config.providers {
        let built: Arc<dyn Provider> = match provider {
            ConfigProvider::OpenAi {
                base_url,
                api_key,
                model,
                local,
                trusted,
                reasoning,
                vision,
                timeout_secs,
            } => {
                let settings = OpenAiSettings {
                    name: name.clone(),
                    base_url: base_url.clone(),
                    api_key: api_key.as_ref().map(|key| key.expose().to_string()),
                    model: model.clone(),
                    local: *local,
                    trusted: *trusted,
                    reasoning: match reasoning {
                        ConfigReasoning::Qwen => ReasoningStyle::Qwen,
                        ConfigReasoning::OpenRouter => ReasoningStyle::OpenRouter,
                        ConfigReasoning::None => ReasoningStyle::None,
                    },
                    vision: *vision,
                    timeout_secs: *timeout_secs,
                };
                Arc::new(
                    OpenAiProvider::new(settings).map_err(|e| HubError::Provider {
                        provider: name.clone(),
                        message: e.to_string(),
                    })?,
                )
            }
            ConfigProvider::Codex {
                binary,
                model,
                trusted,
                timeout_secs,
            } => Arc::new(CodexProvider::new(
                CodexSettings {
                    name: name.clone(),
                    binary: binary.clone(),
                    model: model.clone(),
                    trusted: *trusted,
                    timeout_secs: *timeout_secs,
                    work_dir: config.general.data_dir.join("codex"),
                },
                Arc::new(TokioProcessExecutor),
            )),
        };
        out.push(built);
    }
    Ok(out)
}

/// The role → provider chains, from the config's role lists.
pub(crate) fn chains(config: &Config) -> HashMap<Role, Vec<String>> {
    let mut chains: HashMap<Role, Vec<String>> = HashMap::new();
    chains.insert(Role::QuickPass, config.roles.quick_pass.clone());
    chains.insert(Role::Check, config.roles.check.clone());
    chains.insert(Role::Chat, config.roles.chat.clone());
    chains.insert(Role::Vision, config.roles.vision.clone());
    chains.insert(Role::Tidy, config.roles.tidy.clone());
    // The grader is optional: an empty chain would fail `Router::new`,
    // so an unconfigured grader gets no chain at all — the hub leaves the module
    // out, and a stray Sensitive Grader request is refused by the router anyway.
    if !config.roles.grader.is_empty() {
        chains.insert(Role::Grader, config.roles.grader.clone());
    }
    // The reranker is optional the same way: no chain means the
    // engine's rerank call fails and the search order stands, with no boosts.
    if !config.roles.rerank.is_empty() {
        chains.insert(Role::Rerank, config.roles.rerank.clone());
    }
    // Mentions defaults to the quick-pass chain when unset.
    let mentions = if config.roles.mentions.is_empty() {
        config.roles.quick_pass.clone()
    } else {
        config.roles.mentions.clone()
    };
    chains.insert(Role::Mentions, mentions);
    chains
}

/// The reasoning budgets from `[reasoning.<role>]`, keyed by role. An unknown role name
/// is a warning, not a failure (validation already rejects those; this is defensive).
pub(crate) fn budgets(config: &Config) -> HashMap<Role, ReasoningBudget> {
    let mut budgets: HashMap<Role, ReasoningBudget> = HashMap::new();
    for (name, budget) in &config.reasoning {
        // The same role names as `letopis_config::REASONING_ROLES`.
        let Some(role) = [
            Role::QuickPass,
            Role::Check,
            Role::Chat,
            Role::Vision,
            Role::Tidy,
            Role::Grader,
            Role::Mentions,
        ]
        .into_iter()
        .find(|role| role.as_str() == name) else {
            tracing::warn!(role = %name, "unknown role in [reasoning]; ignored");
            continue;
        };
        budgets.insert(
            role,
            ReasoningBudget {
                max_output_tokens: u32::try_from(budget.max_output_tokens).unwrap_or(u32::MAX),
                timeout_secs: budget.timeout_secs,
            },
        );
    }
    budgets
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::TimeZone;
    use letopis_config::{
        Answer, Attention, Budget, Config, DEFAULT_ANSWER_CONTEXT_TOKENS, Database, Discord,
        Dreaming, General, Pricing, Provider as ConfigProvider, ReasoningStyle, Roles, Schedule,
        Secret, Speech, Vault,
    };
    use std::collections::BTreeMap;

    fn config(mentions: Vec<String>) -> Config {
        let mut providers = BTreeMap::new();
        providers.insert(
            "q".to_string(),
            ConfigProvider::OpenAi {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                api_key: None,
                model: "m".to_string(),
                local: true,
                trusted: true,
                reasoning: ReasoningStyle::None,
                vision: false,
                timeout_secs: 30,
            },
        );
        Config {
            general: General {
                time_zone: TimeZone::UTC,
                data_dir: ".".into(),
            },
            database: Database {
                url: Secret::new("postgres://x"),
            },
            channels: letopis_config::Channels::default(),
            telegram: None,
            discord: Discord {
                token: Secret::new("t"),
                owner_id: 1,
            },
            ntfy: None,
            api: None,
            web: None,
            plugins: letopis_config::Plugins::default(),
            collector: letopis_config::Collector::default(),
            vault: Vault { dir: ".".into() },
            speech: Speech {
                url: "http://127.0.0.1:9/v1/audio/transcriptions".into(),
                model: "w".into(),
                api_key: None,
            },
            embeddings: None,
            providers,
            roles: Roles {
                quick_pass: vec!["q".into()],
                check: vec!["q".into()],
                chat: vec!["q".into()],
                vision: vec!["q".into()],
                tidy: vec!["q".into()],
                grader: vec![],
                rerank: vec![],
                mentions,
            },
            reasoning: BTreeMap::new(),
            schedule: Schedule {
                morning: jiff::civil::Time::constant(8, 0, 0, 0),
                morning_on_first_message: false,
                evening_review: jiff::civil::Time::constant(19, 0, 0, 0),
            },
            dreaming: Dreaming {
                quiet_start: jiff::civil::Time::constant(1, 0, 0, 0),
                quiet_end: jiff::civil::Time::constant(6, 0, 0, 0),
                enabled: true,
                max_model_calls: 1,
                max_minutes: 1,
            },
            pricing: Pricing::default(),
            budget: Budget::default(),
            attention: Attention {
                daily_total: 8,
                proposal_max: 3,
                review_max: 5,
            },
            answer: Answer {
                context_tokens: DEFAULT_ANSWER_CONTEXT_TOKENS,
            },
            search: None,
        }
    }

    #[test]
    fn mentions_defaults_to_quick_pass_chain() {
        let chains = chains(&config(vec![]));
        assert_eq!(chains.get(&Role::Mentions), Some(&vec!["q".to_string()]));
    }

    #[test]
    fn mentions_uses_its_own_chain_when_set() {
        let chains = chains(&config(vec!["cheap".to_string()]));
        assert_eq!(
            chains.get(&Role::Mentions),
            Some(&vec!["cheap".to_string()])
        );
    }
}
