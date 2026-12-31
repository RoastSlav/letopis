//! Validation of the fully built [`Config`], with the exact path in every error message.

use std::collections::BTreeMap;

use crate::ConfigError;
use crate::model::{
    Answer, Attention, Budget, Dreaming, Pricing, Provider, REASONING_ROLES, ReasoningBudget, Roles,
};

/// Validates a built configuration.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the first problem found. The steps below run in
/// a fixed order; keep it.
pub(crate) fn validate(config: &crate::model::Config) -> Result<(), ConfigError> {
    check_owners(config)?;
    check_roles(&config.roles, &config.providers)?;
    check_dreaming(&config.dreaming)?;
    check_providers(&config.providers)?;
    check_reasoning(&config.reasoning)?;
    check_litellm_url(&config.pricing)?;
    check_budget(&config.budget)?;
    check_manual_prices(&config.pricing)?;
    check_answer(&config.answer)?;
    check_attention(&config.attention)?;
    Ok(())
}

/// The user ids: both bots need one; a zero means it was never set.
fn check_owners(config: &crate::model::Config) -> Result<(), ConfigError> {
    if config.discord.owner_id == 0 {
        return Err(invalid(
            "discord.owner_id",
            "set discord.owner_id (your Discord user id: Developer Mode on, then right-click your name → Copy User ID)",
        ));
    }
    if config.telegram.as_ref().is_some_and(|t| t.owner_id == 0) {
        return Err(invalid(
            "telegram.owner_id",
            "set telegram.owner_id (your Telegram user id; a private chat has the same id)",
        ));
    }
    Ok(())
}

/// The dream lane's budgets. The handler timeout follows `max_minutes`: an absurd
/// cap would wedge the lane, so it is bounded here. A window that begins and ends
/// at the same time is ambiguous, and the budgets must leave the run something to
/// do.
fn check_dreaming(dreaming: &Dreaming) -> Result<(), ConfigError> {
    if dreaming.max_minutes > MAX_DREAM_MINUTES {
        return Err(invalid(
            "dreaming.max_minutes",
            format!("must be at most {MAX_DREAM_MINUTES}: the dream lane's timeout follows it"),
        ));
    }
    if dreaming.max_minutes == 0 {
        return Err(invalid(
            "dreaming.max_minutes",
            "must be greater than 0: the dream run needs a window",
        ));
    }
    if dreaming.max_model_calls == 0 {
        return Err(invalid(
            "dreaming.max_model_calls",
            "must be greater than 0: the dream run needs at least one model call",
        ));
    }
    if dreaming.quiet_start == dreaming.quiet_end {
        return Err(invalid(
            "dreaming.quiet_start",
            "must differ from dreaming.quiet_end: the quiet window would be empty",
        ));
    }
    Ok(())
}

/// Every provider has a timeout, and `local = true` only on a genuinely local host.
fn check_providers(providers: &BTreeMap<String, Provider>) -> Result<(), ConfigError> {
    for (name, provider) in providers {
        let timeout = match provider {
            Provider::OpenAi { timeout_secs, .. } | Provider::Codex { timeout_secs, .. } => {
                *timeout_secs
            }
        };
        if timeout == 0 {
            return Err(invalid(
                format!("providers.{name}.timeout_secs"),
                "timeout_secs must be greater than 0",
            ));
        }
        // `local = true` is for a provider that genuinely cannot
        // reach the internet: its base URL's host must be loopback, a private
        // range, a `.local` name or a single label. A cloud provider marked local
        // would price every call as free.
        if let Provider::OpenAi {
            base_url,
            local: true,
            ..
        } = provider
            && !local_host(base_url)
        {
            return Err(invalid(
                format!("providers.{name}.base_url"),
                "local = true requires a loopback, private-range, .local or single-label host",
            ));
        }
    }
    Ok(())
}

/// Every reasoning budget names a known role and has a timeout.
fn check_reasoning(reasoning: &BTreeMap<String, ReasoningBudget>) -> Result<(), ConfigError> {
    for (role, budget) in reasoning {
        if !REASONING_ROLES.contains(&role.as_str()) {
            return Err(invalid(
                format!("reasoning.{role}"),
                format!("unknown role (keys are {})", REASONING_ROLES.join(", ")),
            ));
        }
        if budget.timeout_secs == 0 {
            return Err(invalid(
                format!("reasoning.{role}.timeout_secs"),
                "timeout_secs must be greater than 0",
            ));
        }
    }
    Ok(())
}

/// The price list URL is http(s).
fn check_litellm_url(pricing: &Pricing) -> Result<(), ConfigError> {
    if !pricing.litellm_url.starts_with("http://") && !pricing.litellm_url.starts_with("https://") {
        return Err(invalid("pricing.litellm_url", "must be an http(s) URL"));
    }
    Ok(())
}

/// The soft monthly number is a finite, positive amount of USD (the
/// warning and the report divide by it), and the background reserve is a share
/// of the month between 0 and 1 (0.2 keeps 20% for interactive work).
fn check_budget(budget: &Budget) -> Result<(), ConfigError> {
    if !budget.monthly_usd.is_finite() || budget.monthly_usd <= 0.0 {
        return Err(invalid(
            "budget.monthly_usd",
            "must be a finite, positive number of USD",
        ));
    }
    if !budget.background_reserve.is_finite() || !(0.0..=1.0).contains(&budget.background_reserve) {
        return Err(invalid(
            "budget.background_reserve",
            "must be a share of the month between 0 and 1",
        ));
    }
    Ok(())
}

/// Manual prices are keyed "<provider>/<model>" and are a finite, non-negative
/// number of USD per million tokens.
fn check_manual_prices(pricing: &Pricing) -> Result<(), ConfigError> {
    for (key, price) in &pricing.manual {
        let Some((provider, model)) = key.split_once('/') else {
            return Err(invalid(
                format!("pricing.manual.{key}"),
                "key must be \"<provider>/<model>\"",
            ));
        };
        if provider.is_empty() || model.is_empty() {
            return Err(invalid(
                format!("pricing.manual.{key}"),
                "key must be \"<provider>/<model>\" with both parts non-empty",
            ));
        }
        for (name, value) in [
            ("input_per_mtok", price.input_per_mtok),
            ("output_per_mtok", price.output_per_mtok),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(invalid(
                    format!("pricing.manual.{key}.{name}"),
                    "must be a finite, non-negative number of USD per million tokens",
                ));
            }
        }
    }
    Ok(())
}

/// The answer context budget is a positive number of tokens; a
/// zero budget would show no knowledge at all, an absurd one would overflow
/// any model, so both ends are bounded.
fn check_answer(answer: &Answer) -> Result<(), ConfigError> {
    if answer.context_tokens == 0 {
        return Err(invalid(
            "answer.context_tokens",
            "must be greater than 0: the answer context needs a budget",
        ));
    }
    if answer.context_tokens > MAX_ANSWER_CONTEXT_TOKENS {
        return Err(invalid(
            "answer.context_tokens",
            "must be at most 200000: no answer model takes more",
        ));
    }
    Ok(())
}

/// The attention budget: every number is a count of cards, so
/// at least one each; the review's share is bounded by the review's own
/// bound — the evening review sends at most five cards.
fn check_attention(attention: &Attention) -> Result<(), ConfigError> {
    if attention.daily_total == 0 {
        return Err(invalid(
            "attention.daily_total",
            "must be at least 1: the day's budget needs at least one card",
        ));
    }
    if attention.proposal_max == 0 {
        return Err(invalid(
            "attention.proposal_max",
            "must be at least 1: the proposal cap needs at least one card",
        ));
    }
    if attention.review_max == 0 {
        return Err(invalid(
            "attention.review_max",
            "must be at least 1: the review budget needs at least one card",
        ));
    }
    if attention.review_max > MAX_REVIEW_MAX {
        return Err(invalid(
            "attention.review_max",
            format!(
                "must be at most {MAX_REVIEW_MAX}: the evening review sends at most five cards"
            ),
        ));
    }
    Ok(())
}

/// Every role lists at least one provider and only known ones; `vision` lists only
/// vision-capable providers. The grader role is the exception: it may be
/// empty — unset means the Dreaming grader module is skipped — but when set its
/// names must be known providers.
fn check_roles(roles: &Roles, providers: &BTreeMap<String, Provider>) -> Result<(), ConfigError> {
    let lists: [(&str, &[String]); 5] = [
        ("quick_pass", &roles.quick_pass),
        ("check", &roles.check),
        ("chat", &roles.chat),
        ("vision", &roles.vision),
        ("tidy", &roles.tidy),
    ];
    for (name, list) in lists {
        if list.is_empty() {
            return Err(invalid(
                format!("roles.{name}"),
                "list at least one provider",
            ));
        }
        for (index, provider_name) in list.iter().enumerate() {
            let path = format!("roles.{name}[{index}]");
            let Some(provider) = providers.get(provider_name) else {
                return Err(invalid(path, not_configured(providers)));
            };
            if name == "vision" && !vision_capable(provider) {
                return Err(invalid(path, "names a provider that cannot do vision"));
            }
        }
    }
    // The grader role is optional: empty means unset, and the grader
    // module is then skipped with a reason. When it is set, its names must be
    // known providers like any other role's. The rerank role is optional the same
    // way: unset means no reranker, searches keep their store order. The mentions
    // role is optional too: unset means use the quick-pass chain.
    for (role, names) in [
        ("grader", &roles.grader),
        ("rerank", &roles.rerank),
        ("mentions", &roles.mentions),
    ] {
        for (index, provider_name) in names.iter().enumerate() {
            if !providers.contains_key(provider_name) {
                return Err(invalid(
                    format!("roles.{role}[{index}]"),
                    not_configured(providers),
                ));
            }
        }
    }
    Ok(())
}

/// The refusal for a role naming a provider that is not configured: the typed name never comes back — the user may
/// have pasted a secret into the field — so the message names the configured
/// providers instead, which the user can see in their own file.
fn not_configured(providers: &BTreeMap<String, Provider>) -> String {
    format!(
        "names a provider that is not configured (configured: {})",
        providers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Codex and OpenAI providers marked `vision = true` can describe images.
fn vision_capable(provider: &Provider) -> bool {
    matches!(
        provider,
        Provider::Codex { .. } | Provider::OpenAi { vision: true, .. }
    )
}

/// Whether a base URL's host is one a local provider may have: loopback, a private
/// range, the Tailscale CGNAT range, a `.ts.net` name, a `.local` name or a single
/// label (the user may run a local model on the tailnet). An
/// unparseable URL is not a local host.
fn local_host(base_url: &str) -> bool {
    let Ok(url) = base_url.parse::<url::Url>() else {
        return false;
    };
    match url.host() {
        Some(url::Host::Ipv4(v4)) => v4.is_loopback() || v4.is_private() || tailscale_cgnat(&v4),
        Some(url::Host::Ipv6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_loopback() || v4.is_private() || tailscale_cgnat(&v4),
            None => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
        },
        Some(url::Host::Domain(name)) => {
            name.ends_with(".local") || name.ends_with(".ts.net") || !name.contains('.')
        }
        None => false,
    }
}

/// Whether an address is in the Tailscale CGNAT range 100.64.0.0/10.
fn tailscale_cgnat(address: &std::net::Ipv4Addr) -> bool {
    match address.octets() {
        [100, second, ..] => (64..=127).contains(&second),
        _ => false,
    }
}

/// The cap on `[dreaming] max_minutes`: the dream lane's handler timeout
/// is the budget plus a margin, and the lane must not be wedgeable by a typo.
const MAX_DREAM_MINUTES: u64 = 240;

/// The cap on `[answer] context_tokens`: no answer model takes more,
/// and a typo'd number would otherwise overflow every call.
const MAX_ANSWER_CONTEXT_TOKENS: usize = 200_000;

/// The cap on `[attention] review_max`: the evening review's own bound
/// (`letopis_engine::review::MAX_CARDS`) — five cards a night, and no config
/// number lifts it.
const MAX_REVIEW_MAX: usize = 5;

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}
