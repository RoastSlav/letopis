//! Letopis configuration (ARCHITECTURE.md §2): one TOML file plus `LETOPIS_*` environment
//! overrides, secrets by reference (`env:NAME`, `file:/path`, `secret:NAME` from the database; a lenient
//! resolve mode swaps unresolvable references for placeholders), validated at start with
//! paths in error messages.

mod bootstrap;
mod channels;
mod collector;
mod env;
mod fields;
mod layers;
mod load;
mod model;
mod plugins;
mod raw;
mod secret;
mod telegram;
mod toml_text;
mod validate;

pub use bootstrap::{Bootstrap, load_bootstrap, load_bootstrap_str};
pub use channels::Channels;
pub use collector::{Collector, CollectorClient, CollectorFirefox, CollectorFolders};
pub use fields::{BOOTSTRAP_KEYS, SECRET_FIELDS, check_overlay, is_reference, split_bootstrap};
pub use layers::{layered_table, load_layered, merge_overlay};
pub use load::{load, load_str};
pub use model::{
    Answer, Api, Attention, Budget, Config, DEFAULT_ANSWER_CONTEXT_TOKENS,
    DEFAULT_ATTENTION_DAILY_TOTAL, DEFAULT_ATTENTION_PROPOSAL_MAX, DEFAULT_ATTENTION_REVIEW_MAX,
    DEFAULT_BACKGROUND_RESERVE, DEFAULT_LITELLM_URL, DEFAULT_MONTHLY_USD, DEFAULT_RECALL_FLOOR,
    DEFAULT_SESSION_IDLE_MINUTES, Database, Discord, Dreaming, Embeddings, General, ManualPrice,
    Ntfy, Pricing, Provider, REASONING_ROLES, ReasoningBudget, ReasoningStyle, Roles, Schedule,
    SearchApiKind, SearchBackend, Speech, Vault, Web,
};
pub use plugins::{PluginEntry, Plugins};
pub use secret::{ResolveMode, Secret, SecretValues};
pub use telegram::Telegram;

/// What can go wrong while loading a configuration. The message names the exact path
/// (`roles.check[1]`) so the user knows where to look.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {message}")]
    Read {
        /// The file path.
        path: String,
        /// Why reading failed.
        message: String,
    },
    /// The file was read but the configuration in it is wrong.
    #[error("{path}: {message}")]
    Invalid {
        /// The dotted path to the offending key (or `<file>` for TOML syntax errors).
        path: String,
        /// What is wrong with it.
        message: String,
    },
    /// A secret field holds a literal value where only a reference (`env:`, `file:`,
    /// `secret:`) is allowed.
    #[error(
        "{path}: a secret must be a reference (env:NAME, file:/path or secret:NAME), not a literal value"
    )]
    LiteralSecret {
        /// The dotted path to the field.
        path: String,
    },
}
