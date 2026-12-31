//! The ports every engine service takes, bundled so services hold one `Deps`.

use crate::attention::AttentionSettings;
use letopis_core::chat::ChannelRef;
use letopis_core::ports::{
    ApiClientRepo, AppOutbox, AttentionRepo, CaptureRepo, ChangeLogRead, ChatGateway, Clock,
    Embedder, FileStore, GoldenRepo, ItemRead, JobQueue, KnowledgeWrite, KvStore, MentionRepo,
    ModelCallLog, ModelCallStats, Models, Notifier, PageFetcher, PageRead, PassiveRepo,
    PluginApprovalRepo, PreferenceRepo, ProposalRepo, ReviewRepo, Search, SecretRepo, SettingsRepo,
    Transcriber, TurnRepo, VocabularyRepo,
};
use std::sync::Arc;

/// Every store port in one bound, so services take one `Arc<dyn Store>` instead of ten.
///
/// Blanket-implemented for any type that implements all of them; the in-memory store in the
/// testkit and the Postgres store in `letopis-store` both qualify.
pub trait Store:
    CaptureRepo
    + ItemRead
    + KnowledgeWrite
    + ChangeLogRead
    + PreferenceRepo
    + VocabularyRepo
    + TurnRepo
    + Search
    + JobQueue
    + ReviewRepo
    + MentionRepo
    + ProposalRepo
    + GoldenRepo
    + PageRead
    + PassiveRepo
    + KvStore
    + ModelCallLog
    + ModelCallStats
    + AttentionRepo
    + ApiClientRepo
    + SettingsRepo
    + SecretRepo
    + PluginApprovalRepo
    + AppOutbox
{
}

impl<T> Store for T where
    T: CaptureRepo
        + ItemRead
        + KnowledgeWrite
        + ChangeLogRead
        + PreferenceRepo
        + VocabularyRepo
        + TurnRepo
        + Search
        + JobQueue
        + ReviewRepo
        + MentionRepo
        + ProposalRepo
        + GoldenRepo
        + PageRead
        + PassiveRepo
        + KvStore
        + ModelCallLog
        + ModelCallStats
        + AttentionRepo
        + ApiClientRepo
        + SettingsRepo
        + SecretRepo
        + PluginApprovalRepo
        + AppOutbox
{
}

/// The ports the engine uses. Cheap to clone: every field is an `Arc` or a small value.
#[derive(Clone)]
pub struct Deps {
    /// Every store port, as one object.
    pub store: Arc<dyn Store>,
    /// Content-addressed files (audio, images).
    pub files: Arc<dyn FileStore>,
    /// Model calls by role, through the router.
    pub models: Arc<dyn Models>,
    /// Audio to text, with a language hint and the personal vocabulary.
    pub transcriber: Arc<dyn Transcriber>,
    /// URL to page (title, text, structured data), or a typed error.
    pub fetcher: Arc<dyn PageFetcher>,
    /// The current time (rule R14).
    pub clock: Arc<dyn Clock>,
    /// Messages out to the chat platform (receipts, answers, failures).
    pub chat: Arc<dyn ChatGateway>,
    /// Text embeddings. `None` when no embedder is configured: the embed job is a
    /// no-op and searches carry no query vector.
    pub embedder: Option<Arc<dyn Embedder>>,
    /// One-way pushes (ntfy). `None` when no notifier is configured: the morning
    /// message then goes to the chat only.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// The user's channels, in the order they are tried, where messages that were not
    /// asked for in a conversation go — the morning message, through
    /// [`crate::home::send_home`]. Empty when the hub knows no home channel. Each is a
    /// platform's owner ref (`discord:owner`): the gateway resolves it to the user's
    /// own conversation there.
    pub home: Vec<ChannelRef>,
    /// Whether the morning message also rides on the reply to the first message of the
    /// day (`[schedule] morning_on_first_message`). The engine cannot depend on
    /// `letopis-config`, so the hub copies the plain flag here.
    pub morning_on_first_message: bool,
    /// The morning-message time (`[schedule] morning`): the proposal cards
    /// the dream night queues go out then, not during the night. `None` — no
    /// schedule configured, as in the engine's tests — and the cards go out right
    /// away. The engine cannot depend on `letopis-config`, so the hub copies the
    /// plain time here.
    pub morning_at: Option<jiff::civil::Time>,
    /// The dreaming quiet window `(start, end)` in local time (`[dreaming] quiet_start`
    /// / `quiet_end`; it may wrap midnight). A message inside it never triggers the
    /// first-message morning. `None` — no window configured, as in the engine's tests
    /// — and any time may. The hub copies the plain times here.
    pub quiet_hours: Option<(jiff::civil::Time, jiff::civil::Time)>,
    /// The daily asking budget (`[attention]`): at most this many cards with
    /// answer buttons a local day across all surfaces. The engine cannot depend on
    /// `letopis-config`, so the hub copies the plain numbers here.
    pub attention: AttentionSettings,
}
