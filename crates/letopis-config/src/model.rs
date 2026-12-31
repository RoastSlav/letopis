//! The typed configuration: plain data the hub turns into adapter settings. No adapters are
//! built here (ARCHITECTURE.md §2).

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::civil::Time;
use jiff::tz::TimeZone;
use serde::Deserialize;

use crate::channels::Channels;
use crate::secret::Secret;
use crate::telegram::Telegram;

/// The whole configuration, validated.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// General settings (time zone, data directory).
    pub general: General,
    /// The PostgreSQL database.
    pub database: Database,
    /// The Discord bot.
    pub discord: Discord,
    /// Where proactive messages go (`[channels]`, optional).
    pub channels: Channels,
    /// The Telegram bot (`[telegram]`, optional).
    pub telegram: Option<Telegram>,
    /// The ntfy push notifier, when configured.
    pub ntfy: Option<Ntfy>,
    /// The HTTP API, when `[api]` is configured.
    pub api: Option<Api>,
    /// The web UI, when `[web]` is configured.
    pub web: Option<Web>,
    /// The Markdown vault.
    pub vault: Vault,
    /// Speech-to-text endpoint.
    pub speech: Speech,
    /// Embeddings endpoint, when configured.
    pub embeddings: Option<Embeddings>,
    /// Model providers, by name.
    pub providers: BTreeMap<String, Provider>,
    /// Which providers each role tries, in order.
    pub roles: Roles,
    /// Reasoning budgets, keyed by role name.
    pub reasoning: BTreeMap<String, ReasoningBudget>,
    /// When the recurring daily jobs run.
    pub schedule: Schedule,
    /// The nightly dreaming run: the quiet window and its per-run limits.
    pub dreaming: Dreaming,
    /// How model calls are priced and the public LiteLLM price list refreshed from.
    pub pricing: Pricing,
    /// The monthly budget: the soft number, the opt-in hard cap and the background
    /// reserve.
    pub budget: Budget,
    /// The daily asking budget: one ledger of what Bayun asked, with the caps.
    pub attention: Attention,
    /// The answer step.
    pub answer: Answer,
    /// The plugin host's settings (`[plugins]`, optional).
    pub plugins: crate::plugins::Plugins,
    /// The collector's settings (`[collector.<client>]`, optional): what the desktop
    /// collector may override for one API client.
    pub collector: crate::collector::Collector,
    /// The web search backend, when `[search]` is configured: the
    /// answer's `web_search` tool is on by default when a backend is configured.
    pub search: Option<SearchBackend>,
}

/// General settings.
#[derive(Debug, Clone, PartialEq)]
pub struct General {
    /// The user's IANA time zone, e.g. `Europe/Sofia`.
    pub time_zone: TimeZone,
    /// Where files (audio, images) and exports live.
    pub data_dir: PathBuf,
}

/// The PostgreSQL database.
#[derive(Debug, Clone, PartialEq)]
pub struct Database {
    /// The connection URL (a secret).
    pub url: Secret,
}

/// The Discord bot.
#[derive(Debug, Clone, PartialEq)]
pub struct Discord {
    /// The bot token (a secret).
    pub token: Secret,
    /// The user's Discord user id.
    pub owner_id: u64,
}

/// The ntfy push notifier (optional section).
#[derive(Debug, Clone, PartialEq)]
pub struct Ntfy {
    /// The ntfy server base URL.
    pub url: String,
    /// The push topic (a secret: anyone with it can read the topic).
    pub topic: Secret,
    /// An optional ntfy access token (a secret).
    pub token: Option<Secret>,
}

/// The HTTP API (optional section): where `letopis serve` listens.
#[derive(Debug, Clone, PartialEq)]
pub struct Api {
    /// The address the API server binds.
    pub listen: std::net::SocketAddr,
    /// The lowest cosine similarity an item may have to be recalled unasked
    /// (`/v1/recall`); [`DEFAULT_RECALL_FLOOR`] when the key is absent.
    pub recall_floor: f32,
    /// Minutes an assistant session must be quiet before its owner messages are filed
    /// (1-720); [`DEFAULT_SESSION_IDLE_MINUTES`] when the key is absent.
    pub session_idle_minutes: u32,
    /// The `Host` values the MCP endpoint (`/mcp`) accepts, as hostnames or `host:port`
    /// (a name without a port matches any port). `None` keeps the MCP library's default,
    /// the loopback names, which is what protects a local server from DNS rebinding.
    pub allowed_hosts: Option<Vec<String>>,
}

/// The web UI (optional section): where `letopis serve` listens for the browser pages.
#[derive(Debug, Clone, PartialEq)]
pub struct Web {
    /// The address the web server binds.
    pub listen: std::net::SocketAddr,
}

/// The session idle time when `[api] session_idle_minutes` is not set.
pub const DEFAULT_SESSION_IDLE_MINUTES: u32 = 15;

/// The recall floor when `[api] recall_floor` is not set: just above what small talk
/// scores against the user's items (0.38-0.49) and below real matches (0.52 and up).
pub const DEFAULT_RECALL_FLOOR: f32 = 0.55;

/// The Markdown vault.
#[derive(Debug, Clone, PartialEq)]
pub struct Vault {
    /// The vault root directory.
    pub dir: PathBuf,
}

/// The speech-to-text endpoint (OpenAI-compatible `/audio/transcriptions`).
#[derive(Debug, Clone, PartialEq)]
pub struct Speech {
    /// The endpoint URL.
    pub url: String,
    /// The model name.
    pub model: String,
    /// An optional API key (a secret).
    pub api_key: Option<Secret>,
}

/// The embeddings endpoint (OpenAI-compatible `/embeddings`, optional section).
#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings {
    /// The API base URL.
    pub base_url: String,
    /// The model name.
    pub model: String,
    /// An optional API key (a secret).
    pub api_key: Option<Secret>,
}

/// A model provider.
#[derive(Debug, Clone, PartialEq)]
pub enum Provider {
    /// Any OpenAI-compatible HTTP API.
    OpenAi {
        /// The API base URL.
        base_url: String,
        /// The API key (a secret), when the endpoint needs one.
        api_key: Option<Secret>,
        /// The model name.
        model: String,
        /// Free of charge (and a private host).
        local: bool,
        /// May receive sensitive personal data.
        trusted: bool,
        /// How reasoning is switched on for this provider.
        reasoning: ReasoningStyle,
        /// Whether the provider handles images.
        vision: bool,
        /// Per-request timeout in seconds.
        timeout_secs: u64,
    },
    /// The Codex CLI on a subscription.
    Codex {
        /// The CLI binary (argv only, never a shell).
        binary: String,
        /// The model name, when the CLI should use a specific one.
        model: Option<String>,
        /// May receive sensitive personal data.
        trusted: bool,
        /// Per-invocation timeout in seconds.
        timeout_secs: u64,
    },
}

/// How a provider switches reasoning on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningStyle {
    /// The Qwen style (`enable_thinking`).
    Qwen,
    /// The OpenRouter style (`reasoning` object).
    OpenRouter,
    /// No reasoning.
    #[default]
    None,
}

/// A reasoning budget for one role: one attempt, then the plain fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReasoningBudget {
    /// Token cap for the reasoning attempt.
    pub max_output_tokens: u64,
    /// Time cap for the reasoning attempt, in seconds.
    pub timeout_secs: u64,
}

/// Which providers each role tries, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Roles {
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
    /// Providers for the Dreaming sample grader: a stronger
    /// cloud model, weak evidence only. Empty when unset — no local fallback is
    /// needed, and the grader module is then skipped with a reason.
    pub grader: Vec<String>,
    /// Providers for the rerank role: an OpenAI-compatible `/rerank`
    /// or cross-encoder endpoint. Empty when unset — searches then keep their store
    /// order and no boosts are applied.
    pub rerank: Vec<String>,
    /// Providers for the mentions step. Empty when unset — then it uses the
    /// quick-pass chain (same model by default).
    pub mentions: Vec<String>,
}

/// The role names a `[reasoning.<role>]` budget may name: the roles the router can
/// spend a reasoning attempt on. `rerank` is not one — it has no reasoning switch.
pub const REASONING_ROLES: [&str; 7] = [
    "quick_pass",
    "check",
    "chat",
    "vision",
    "tidy",
    "grader",
    "mentions",
];

/// When the recurring daily jobs run, local time.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// The morning message.
    pub morning: Time,
    /// Or with the reply to the first message of the day.
    pub morning_on_first_message: bool,
    /// The evening review.
    pub evening_review: Time,
}

/// The nightly dreaming run: one `dream` job inside the quiet window
/// that checks a wake gate and then runs its modules. The old `[schedule] tidy`
/// key is still read as a fallback for `quiet_start`, with a warning.
#[derive(Debug, Clone, PartialEq)]
pub struct Dreaming {
    /// The quiet window begins, local time (01:00).
    pub quiet_start: Time,
    /// The quiet window ends, local time (06:00); no module starts after
    /// it.
    pub quiet_end: Time,
    /// Whether the dream job runs at all.
    pub enabled: bool,
    /// Model calls per run.
    pub max_model_calls: u32,
    /// Minutes per run.
    pub max_minutes: u64,
}

/// Pricing settings: every model call is priced, fail-closed, from the
/// provider's report, the public LiteLLM list, a manual price or "local".
#[derive(Debug, Clone, PartialEq)]
pub struct Pricing {
    /// Whether the public LiteLLM price list is downloaded daily (on
    /// by default, opt-out).
    pub litellm: bool,
    /// The raw URL of the LiteLLM price list
    /// (`model_prices_and_context_window.json`).
    pub litellm_url: String,
    /// Manual prices, keyed `<provider>/<model>`.
    pub manual: BTreeMap<String, ManualPrice>,
}

impl Default for Pricing {
    fn default() -> Self {
        Self {
            litellm: true,
            litellm_url: DEFAULT_LITELLM_URL.to_string(),
            manual: BTreeMap::new(),
        }
    }
}

/// The default raw URL of the LiteLLM price list.
pub const DEFAULT_LITELLM_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";

/// The monthly budget. The: **no hard
/// cap by default** — price and log everything, warn at 80% of a soft number; a hard
/// cap is opt-in.
#[derive(Debug, Clone, PartialEq)]
pub struct Budget {
    /// The soft monthly number in USD: the baseline of the report and of the
    /// warning that fires at 80% of it.
    pub monthly_usd: f64,
    /// Whether cloud calls are refused once the month is over the cap (opt-in;
    /// off by default). Background roles are refused earlier, at
    /// `monthly_usd × (1 − background_reserve)`.
    pub hard_cap: bool,
    /// The share of the month kept for interactive work: with the hard cap on,
    /// background roles (tidy and the Dreaming sample grader) are refused
    /// once spend reaches `monthly_usd × (1 − background_reserve)`.
    pub background_reserve: f64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            monthly_usd: DEFAULT_MONTHLY_USD,
            hard_cap: false,
            background_reserve: DEFAULT_BACKGROUND_RESERVE,
        }
    }
}

/// The default soft monthly number in USD.
pub const DEFAULT_MONTHLY_USD: f64 = 20.0;
/// The default background reserve: the share of the month kept for interactive
/// work, so background roles stop at 80% of the soft number.
pub const DEFAULT_BACKGROUND_RESERVE: f64 = 0.2;

/// One manual price in USD per million tokens (`[pricing.manual]`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ManualPrice {
    /// USD per million input (prompt) tokens.
    pub input_per_mtok: f64,
    /// USD per million output (completion) tokens.
    pub output_per_mtok: f64,
}

/// The daily asking budget: at most [`daily_total`](Self::daily_total) cards
/// with answer buttons a local day across all surfaces — proposals at most
/// [`proposal_max`](Self::proposal_max) of them, review at most [`review_max`](Self::review_max).
/// The defaults are for; the engine keeps the same numbers
/// as its own defaults (`letopis_engine::attention::AttentionSettings`).
#[derive(Debug, Clone, PartialEq)]
pub struct Attention {
    /// At most this many asking cards per local day, across all surfaces.
    pub daily_total: usize,
    /// At most this many of them are proposal cards.
    pub proposal_max: usize,
    /// At most this many of them are review cards.
    pub review_max: usize,
}

/// The default asking budget: 8 a day, proposals at most 3, review at most 5.
pub const DEFAULT_ATTENTION_DAILY_TOTAL: usize = 8;
/// The default proposal share of the asking budget: 3 a day.
pub const DEFAULT_ATTENTION_PROPOSAL_MAX: usize = 3;
/// The default review share of the asking budget: 5 a day.
pub const DEFAULT_ATTENTION_REVIEW_MAX: usize = 5;

impl Default for Attention {
    fn default() -> Self {
        Self {
            daily_total: DEFAULT_ATTENTION_DAILY_TOTAL,
            proposal_max: DEFAULT_ATTENTION_PROPOSAL_MAX,
            review_max: DEFAULT_ATTENTION_REVIEW_MAX,
        }
    }
}

/// The answer step: how much knowledge the answer prompt carries.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The token budget the answer context fills items to: items go in
    /// rank order until the budget is full, replacing the old fixed 15 items × 150
    /// chars. Sized for the answer model — the default suits a 128k-context model.
    pub context_tokens: usize,
}

/// The default answer context budget, in tokens.
pub const DEFAULT_ANSWER_CONTEXT_TOKENS: usize = 4096;

impl Default for Answer {
    fn default() -> Self {
        Self {
            context_tokens: DEFAULT_ANSWER_CONTEXT_TOKENS,
        }
    }
}

/// The web search backend, chosen in `[search]`: the model provider's
/// own search (the Codex CLI's built-in web search) or a search API.
#[derive(Debug, Clone, PartialEq)]
pub enum SearchBackend {
    /// The model provider's own search: the Codex CLI's built-in web search, run with
    /// `web_search = "live"` (checked on this machine, codex-cli 0.174.0 — a top-level
    /// config key, not a CLI flag).
    Provider {
        /// The `codex` binary.
        binary: String,
        /// The model id, when the config names one.
        model: Option<String>,
        /// Per-invocation timeout in seconds.
        timeout_secs: u64,
    },
    /// A search API: Brave Search or a SearXNG instance.
    Api {
        /// Which API.
        kind: SearchApiKind,
        /// The SearXNG instance URL (required for `searxng`), or a Brave endpoint
        /// override.
        base_url: Option<String>,
        /// The Brave API key (required for `brave`).
        api_key: Option<Secret>,
        /// Per-invocation timeout in seconds: the configured
        /// `[search] timeout_secs`, default 10.
        timeout_secs: u64,
    },
}

/// Which search API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchApiKind {
    /// The Brave Search API.
    Brave,
    /// A SearXNG metasearch instance (JSON format).
    SearXng,
}
