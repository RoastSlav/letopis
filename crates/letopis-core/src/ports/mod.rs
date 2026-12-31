//! Ports: the traits adapters implement and the engine uses (see ARCHITECTURE.md).
//!
//! All are object-safe and `Send + Sync`, used as `Arc<dyn Port>`.

mod admin;
mod api_clients;
mod app_chat;
mod attention;
mod budget;
mod captures;
mod change_log;
mod chat;
mod golden;
mod io;
mod jobs;
mod models;
mod passive;
mod plugin_tools;
mod plugins;
mod secrets;
mod settings;
mod settings_admin;
mod status_source;
mod store;
mod turns;
mod web_auth;
mod web_search;

pub use admin::{AdminError, AdminPort};
pub use api_clients::ApiClientRepo;
pub use app_chat::{
    APP_MESSAGE_LIMIT_MAX, AppDirection, AppMessage, AppOutbox, NewAppMessage, valid_app_channel,
    valid_message_key,
};
pub use attention::AttentionRepo;
pub use budget::{BudgetGate, BudgetRefusal};
pub use captures::{CaptureJob, CaptureRepo};
pub use change_log::ChangeLogRead;
pub use chat::{ChatGateway, InboundHandler, Notifier};
pub use golden::GoldenRepo;
pub use io::{
    Clock, FileStore, PageFetcher, ProcessExecutor, ProcessOutput, ProcessSpec, VaultWriter,
};
pub use jobs::JobQueue;
pub use models::{
    CallSpend, Embedder, ModelCallLog, ModelCallStats, Models, Transcriber, UsageRow,
};
pub use passive::PassiveRepo;
pub use plugin_tools::{PluginCallError, PluginToolInfo, PluginTools};
pub use plugins::{PluginApproval, PluginApprovalRepo};
pub use secrets::SecretRepo;
pub use settings::SettingsRepo;
pub use settings_admin::{SettingsAdmin, SettingsAdminError};
pub use status_source::StatusSource;
pub use store::{
    ItemQuery, ItemRead, KnowledgeWrite, KvStore, LinkInfo, MentionRepo, MentionStat, PageRead,
    PreferenceRepo, ProposalRepo, ReviewRepo, Search, SearchHit, SearchQuery, VocabularyRepo,
};
pub use turns::TurnRepo;
pub use web_auth::WebAuthRepo;
pub use web_search::{
    MAX_RESULTS, SNIPPET_CAP, SearchBackendKind, SearchResult, TITLE_CAP, WebSearch, result_url,
};
