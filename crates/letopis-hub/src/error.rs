//! The hub's error type.

use letopis_config::ConfigError;
use letopis_core::error::{ChatError, FetchError, ModelError, StoreError};

/// What can go wrong while building the hub.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    /// The database could not be reached or migrated.
    #[error("database: {0}")]
    Database(#[from] StoreError),
    /// An API client could not be used: unknown or revoked (a plain
    /// message, never the `database: not found` prefix).
    #[error("client: {0}")]
    Client(String),
    /// A model provider could not be built.
    #[error("provider {provider}: {message}")]
    Provider {
        /// The provider's configured name.
        provider: String,
        /// Why it could not be built.
        message: String,
    },
    /// A model-side adapter (router, embedder, transcriber) could not be built.
    #[error("models: {0}")]
    Models(#[from] ModelError),
    /// The page fetcher could not be built.
    #[error("fetcher: {0}")]
    Fetcher(#[from] FetchError),
    /// The web search backend could not be built.
    #[error("web search: {0}")]
    WebSearch(#[from] letopis_core::error::WebSearchError),
    /// The ntfy notifier could not be built.
    #[error("ntfy: {0}")]
    Chat(#[from] ChatError),
    /// The HTTP API could not bind or serve.
    #[error("api: {0}")]
    Api(String),
    /// The web UI could not bind or serve.
    #[error("web server: {0}")]
    Web(String),
    /// An engine service failed.
    #[error("engine: {0}")]
    Engine(#[from] letopis_engine::error::EngineError),
    /// The configuration could not be loaded.
    #[error("config: {0}")]
    Config(#[from] ConfigError),
    /// A stored secret could not be sealed, opened or used.
    #[error("secret: {0}")]
    Secret(String),
    /// The settings stored in the database could not be used.
    #[error("settings: {0}")]
    Settings(String),
    /// A plugin command could not be carried out.
    #[error("plugin: {0}")]
    Plugin(String),
    /// An undo was refused: the run is unknown, or its suffix is too short or ambiguous.
    #[error("{0}")]
    Undo(String),
    /// A file on disk could not be read, written or named.
    #[error("file: {0}")]
    File(String),
}
