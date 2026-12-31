//! The raw TOML sections and the builders that turn them into typed settings: one
//! `Raw*` struct per section, every key
//! optional where it has a default, and the `build_*` functions that apply the
//! defaults and resolve the secrets. The `[search]` section and its builder live in
//! the `search` part.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::civil::Time;
use serde::Deserialize;

use crate::ConfigError;
use crate::load::parse_time;
use crate::model::{
    Attention, Budget, DEFAULT_BACKGROUND_RESERVE, DEFAULT_MONTHLY_USD, Dreaming, ManualPrice,
    Pricing, Provider, ReasoningStyle,
};
use crate::secret::{self, Refs};

mod search;

pub(crate) use search::{RawSearch, build_search};

/// The quiet start: `[dreaming] quiet_start` when set, else the old `[schedule] tidy`
/// (warned about where it is read), else `01:00`.
pub(super) fn build_dreaming(
    raw: Option<&RawDreaming>,
    legacy_tidy: Option<Time>,
) -> Result<Dreaming, ConfigError> {
    let quiet_start = match (raw.and_then(|raw| raw.quiet_start.as_deref()), legacy_tidy) {
        (Some(value), _) => parse_time("dreaming.quiet_start", value)?,
        (None, Some(at)) => at,
        (None, None) => parse_time("dreaming.quiet_start", DEFAULT_QUIET_START)?,
    };
    let quiet_end = match raw.and_then(|raw| raw.quiet_end.as_deref()) {
        Some(value) => parse_time("dreaming.quiet_end", value)?,
        None => parse_time("dreaming.quiet_end", DEFAULT_QUIET_END)?,
    };
    let enabled = raw.and_then(|raw| raw.enabled).unwrap_or(true);
    let max_model_calls = raw
        .and_then(|raw| raw.max_model_calls)
        .unwrap_or(DEFAULT_MAX_MODEL_CALLS);
    let max_minutes = raw
        .and_then(|raw| raw.max_minutes)
        .unwrap_or(DEFAULT_MAX_MINUTES);
    Ok(Dreaming {
        quiet_start,
        quiet_end,
        enabled,
        max_model_calls,
        max_minutes,
    })
}

/// The `[pricing]` section, optional: the daily LiteLLM download is on by
/// default, the URL has its default, and manual prices
/// are empty until the user sets them.
pub(super) fn build_pricing(raw: Option<&RawPricing>) -> Pricing {
    let defaults = Pricing::default();
    let Some(raw) = raw else {
        return defaults;
    };
    Pricing {
        litellm: raw.litellm.unwrap_or(defaults.litellm),
        litellm_url: raw
            .litellm_url
            .clone()
            .unwrap_or_else(|| defaults.litellm_url.clone()),
        manual: raw.manual.clone().unwrap_or_default(),
    }
}

/// The `[budget]` section, optional: the soft monthly number, the opt-in
/// hard cap (off by default) and the background
/// reserve all have their defaults.
pub(super) fn build_budget(raw: Option<&RawBudget>) -> Budget {
    let defaults = Budget::default();
    let Some(raw) = raw else {
        return defaults;
    };
    Budget {
        monthly_usd: raw.monthly_usd.unwrap_or(DEFAULT_MONTHLY_USD),
        hard_cap: raw.hard_cap.unwrap_or(defaults.hard_cap),
        background_reserve: raw.background_reserve.unwrap_or(DEFAULT_BACKGROUND_RESERVE),
    }
}

/// The `[attention]` section, optional: the daily asking budget's three
/// numbers have their defaults (8 a day, proposals 3,
/// review 5).
pub(super) fn build_attention(raw: Option<&RawAttention>) -> Attention {
    let defaults = Attention::default();
    let Some(raw) = raw else {
        return defaults;
    };
    Attention {
        daily_total: raw.daily_total.unwrap_or(defaults.daily_total),
        proposal_max: raw.proposal_max.unwrap_or(defaults.proposal_max),
        review_max: raw.review_max.unwrap_or(defaults.review_max),
    }
}

/// Converts one raw provider table, resolving its API key secret.
pub(super) fn build_provider(
    name: &str,
    raw: RawProvider,
    refs: &Refs<'_>,
) -> Result<Provider, ConfigError> {
    match raw {
        RawProvider::OpenAi {
            base_url,
            api_key,
            model,
            local,
            trusted,
            reasoning,
            vision,
            timeout_secs,
        } => {
            let api_key = api_key
                .map(|key| secret::resolve(&format!("providers.{name}.api_key"), &key, refs))
                .transpose()?;
            Ok(Provider::OpenAi {
                base_url,
                api_key,
                model,
                local,
                trusted: trusted.unwrap_or(local),
                reasoning,
                vision,
                timeout_secs,
            })
        }
        RawProvider::Codex {
            binary,
            model,
            trusted,
            timeout_secs,
        } => Ok(Provider::Codex {
            binary,
            model,
            trusted: trusted.unwrap_or(false),
            timeout_secs,
        }),
    }
}

fn default_codex_binary() -> String {
    "codex".to_string()
}

fn default_timeout_secs() -> u64 {
    180
}

fn default_morning() -> String {
    "08:30".to_string()
}

fn default_evening_review() -> String {
    "19:00".to_string()
}

fn default_true() -> bool {
    true
}

/// The quiet window's defaults.
const DEFAULT_QUIET_START: &str = "01:00";
const DEFAULT_QUIET_END: &str = "06:00";
const DEFAULT_MAX_MODEL_CALLS: u32 = 20;
const DEFAULT_MAX_MINUTES: u64 = 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawGeneral {
    /// The IANA time zone name.
    pub time_zone: String,
    /// The data directory.
    pub data_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDatabase {
    /// The connection URL (a secret reference).
    pub url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDiscord {
    /// The bot token (a secret reference).
    pub token: String,
    /// The user's Discord user id.
    pub owner_id: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawNtfy {
    /// The ntfy server base URL.
    pub url: String,
    /// The push topic (a secret reference).
    pub topic: String,
    /// An optional access token (a secret reference).
    pub token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawApi {
    /// The listen address, `ip:port`.
    pub listen: String,
    /// The lowest cosine similarity a recalled item may have (0.0-1.0).
    pub recall_floor: Option<f32>,
    /// Minutes of quiet after which an assistant session's messages are filed (1-720).
    pub session_idle_minutes: Option<u32>,
    /// The `Host` values the MCP endpoint accepts.
    pub allowed_hosts: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWeb {
    /// The listen address, `ip:port`.
    pub listen: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawVault {
    /// The vault root directory.
    pub dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSpeech {
    /// The endpoint URL.
    pub url: String,
    /// The model name.
    pub model: String,
    /// An optional API key (a secret reference).
    pub api_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawEmbeddings {
    /// The API base URL.
    pub base_url: String,
    /// The model name.
    pub model: String,
    /// An optional API key (a secret reference).
    pub api_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawRoles {
    /// Providers for the quick pass.
    pub quick_pass: Vec<String>,
    /// Providers for the check step.
    pub check: Vec<String>,
    /// Providers for chat answers.
    pub chat: Vec<String>,
    /// Providers for image description.
    pub vision: Vec<String>,
    /// Providers for the tidy pass.
    pub tidy: Vec<String>,
    /// Providers for the Dreaming sample grader. Optional: empty when
    /// unset, and the grader module is then skipped with a reason.
    #[serde(default)]
    pub grader: Vec<String>,
    /// Providers for the rerank role. Optional: empty when unset,
    /// and searches then keep their store order with no boosts.
    #[serde(default)]
    pub rerank: Vec<String>,
    /// Providers for the mentions step. Optional: empty when unset, then the
    /// quick-pass chain is used.
    #[serde(default)]
    pub mentions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawReasoningBudget {
    /// Token cap for the reasoning attempt.
    pub max_output_tokens: u64,
    /// Time cap for the reasoning attempt, in seconds.
    pub timeout_secs: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSchedule {
    /// The morning message, `HH:MM`.
    #[serde(default = "default_morning")]
    pub morning: String,
    /// The evening review, `HH:MM`.
    #[serde(default = "default_evening_review")]
    pub evening_review: String,
    /// The old nightly tidy: deprecated, read as a fallback for
    /// `[dreaming] quiet_start` with a warning. `None` when the key is not there.
    #[serde(default)]
    pub tidy: Option<String>,
    /// Whether the morning message rides the first message of the day.
    #[serde(default = "default_true")]
    pub morning_on_first_message: bool,
}

/// The `[dreaming]` section, optional: every key has its default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawDreaming {
    /// The quiet window begins, `HH:MM`.
    #[serde(default)]
    pub quiet_start: Option<String>,
    /// The quiet window ends, `HH:MM`.
    #[serde(default)]
    pub quiet_end: Option<String>,
    /// Whether the dream job runs at all.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Model calls per run.
    #[serde(default)]
    pub max_model_calls: Option<u32>,
    /// Minutes per run.
    #[serde(default)]
    pub max_minutes: Option<u64>,
}

/// The `[pricing]` section, optional: every key has its default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawPricing {
    /// Whether the daily download runs.
    #[serde(default)]
    pub litellm: Option<bool>,
    /// The price list URL.
    #[serde(default)]
    pub litellm_url: Option<String>,
    /// Manual prices, keyed `<provider>/<model>`.
    #[serde(default)]
    pub manual: Option<BTreeMap<String, ManualPrice>>,
}

/// The `[budget]` section, optional: every key has its default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawBudget {
    /// The soft monthly number, USD.
    #[serde(default)]
    pub monthly_usd: Option<f64>,
    /// Whether the hard cap is on.
    #[serde(default)]
    pub hard_cap: Option<bool>,
    /// The background reserve, a share of the month.
    #[serde(default)]
    pub background_reserve: Option<f64>,
}

/// The `[attention]` section, optional: every key has its default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAttention {
    /// At most this many asking cards per local day, across all surfaces.
    #[serde(default)]
    pub daily_total: Option<usize>,
    /// At most this many of them are proposal cards.
    #[serde(default)]
    pub proposal_max: Option<usize>,
    /// At most this many of them are review cards.
    #[serde(default)]
    pub review_max: Option<usize>,
}

/// The `[answer]` section, optional: every key has its default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAnswer {
    /// The token budget the answer context fills items to.
    #[serde(default)]
    pub context_tokens: Option<usize>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum RawProvider {
    /// An OpenAI-compatible HTTP API.
    OpenAi {
        /// The API base URL.
        base_url: String,
        /// The model name.
        model: String,
        /// An optional API key (a secret reference).
        #[serde(default)]
        api_key: Option<String>,
        /// Free of charge (and a private host).
        #[serde(default)]
        local: bool,
        /// May receive sensitive personal data; defaults to `local`.
        #[serde(default)]
        trusted: Option<bool>,
        /// How reasoning is switched on.
        #[serde(default)]
        reasoning: ReasoningStyle,
        /// Whether the provider handles images.
        #[serde(default)]
        vision: bool,
        /// Per-request timeout in seconds.
        #[serde(default = "default_timeout_secs")]
        timeout_secs: u64,
    },
    /// The Codex CLI on a subscription.
    Codex {
        /// The CLI binary (argv only, never a shell).
        #[serde(default = "default_codex_binary")]
        binary: String,
        /// The model name, when the CLI should use a specific one.
        #[serde(default)]
        model: Option<String>,
        /// May receive sensitive personal data; defaults to false.
        #[serde(default)]
        trusted: Option<bool>,
        /// Per-invocation timeout in seconds.
        #[serde(default = "default_timeout_secs")]
        timeout_secs: u64,
    },
}
