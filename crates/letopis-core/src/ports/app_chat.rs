//! The web chat's outbox port: the conversation the user's chat page reads.

use crate::chat::{Button, ChannelRef};
use crate::error::StoreError;
use async_trait::async_trait;
use jiff::Timestamp;

/// Which way a message in the web chat went: the user typed it (`In`), or the hub said it
/// (`Out`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppDirection {
    /// The user's message, typed or spoken in the chat.
    In,
    /// The hub's message: a receipt, an answer, a card with buttons.
    Out,
}

impl AppDirection {
    /// The direction as the database spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
        }
    }

    /// The direction from the database's spelling; `None` for anything else.
    #[must_use]
    #[expect(
        clippy::should_implement_trait,
        reason = "the port names its helper from_str, and it is not the std trait: it answers with an Option, not a Result"
    )]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "in" => Some(Self::In),
            "out" => Some(Self::Out),
            _ => None,
        }
    }
}

/// The longest `<local>` part of an app channel.
const APP_LOCAL_MAX: usize = 40;

/// Whether `channel` is a web chat channel: `app:<local>`, with `<local>` 1-40 characters of
/// `A-Za-z0-9_-`. Both stores refuse anything else, so the rule lives here once.
#[must_use]
pub fn valid_app_channel(channel: &ChannelRef) -> bool {
    let Some((platform, local)) = channel.0.split_once(':') else {
        return false;
    };
    platform == crate::chat::APP_PLATFORM
        && !local.is_empty()
        && local.len() <= APP_LOCAL_MAX
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Whether `key` is a message key: a UUID, the shape the browser's
/// `crypto.randomUUID()` makes. The routes refuse anything else with a
/// `400`, so the rule lives here once.
#[must_use]
pub fn valid_message_key(key: &str) -> bool {
    uuid::Uuid::parse_str(key).is_ok()
}

/// One message to write into the web chat.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAppMessage {
    /// The conversation.
    pub channel: ChannelRef,
    /// Which way it went.
    pub direction: AppDirection,
    /// The text (Markdown; the page renders it).
    pub text: String,
    /// Buttons under the message, in order (a spent row is empty).
    pub buttons: Vec<Button>,
    /// The answer's typed lines, when the message is one.
    pub lines: Vec<crate::chat::AnswerLine>,
    /// Images to show, by SHA-256.
    pub images: Vec<String>,
    /// The row this message answers, when it is an answer.
    pub reply_to: Option<i64>,
}

/// One stored row of the web chat conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct AppMessage {
    /// Its id: the order of the conversation.
    pub id: i64,
    /// Its change counter: every insert, edit and reaction change takes a new one, so a poller
    /// that remembers the highest `seq` it saw gets new **and** changed rows.
    pub seq: i64,
    /// The conversation.
    pub channel: ChannelRef,
    /// Which way it went.
    pub direction: AppDirection,
    /// The text.
    pub text: String,
    /// Buttons under the message.
    pub buttons: Vec<Button>,
    /// The answer's typed lines, when the message is one.
    pub lines: Vec<crate::chat::AnswerLine>,
    /// Images to show, by SHA-256.
    pub images: Vec<String>,
    /// The emoji on the message (reactions), in the order they were added.
    pub reactions: Vec<String>,
    /// The row this message answers.
    pub reply_to: Option<i64>,
    /// When it was written.
    pub at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When its handler ran and the message is no longer lost: `None` for
    /// a row without a key, and for a keyed row filed but never handled — a resend
    /// runs the handler again on it.
    pub handled_at: Option<Timestamp>,
}

/// The most rows one read of the web chat returns.
pub const APP_MESSAGE_LIMIT_MAX: u32 = 500;

/// The web chat's outbox: where everything the hub says back is kept, so the
/// owner's chat page can poll it. Rows are never retired by time: the conversation
/// is read whole.
#[async_trait]
pub trait AppOutbox: Send + Sync {
    /// Writes one message. A channel that is not `app:<local>` is refused with
    /// [`StoreError::Invalid`].
    async fn add_app_message(
        &self,
        message: NewAppMessage,
        at: Timestamp,
    ) -> Result<AppMessage, StoreError>;

    /// Writes one message with the browser's key: a key the channel
    /// already filed returns that row with `true`, and files nothing; any other key
    /// (and `None`, which works as [`add_app_message`](Self::add_app_message) does)
    /// files the row with `false`. The second answer of a send whose first answer
    /// was lost is the first row again, never a second one.
    async fn add_app_message_keyed(
        &self,
        message: NewAppMessage,
        key: Option<&str>,
        at: Timestamp,
    ) -> Result<(AppMessage, bool), StoreError>;

    /// Marks one row as handled: its handler ran, so a resend with its key
    /// comes back without running the handler again. An unknown id is
    /// [`StoreError::NotFound`].
    async fn mark_app_message_handled(&self, id: i64, at: Timestamp) -> Result<(), StoreError>;

    /// One message by id; `None` for an unknown id.
    async fn app_message(&self, id: i64) -> Result<Option<AppMessage>, StoreError>;

    /// Edits one message. `text: Some` replaces the text and clears `lines` (the text is then
    /// the truth); the buttons are always replaced, an empty list spending them.
    async fn edit_app_message(
        &self,
        id: i64,
        text: Option<&str>,
        buttons: &[Button],
        at: Timestamp,
    ) -> Result<(), StoreError>;

    /// Puts an emoji on the message (`on = true`, once: no duplicates) or takes it off.
    /// An unknown id is [`StoreError::NotFound`].
    async fn set_app_reaction(
        &self,
        id: i64,
        emoji: &str,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError>;

    /// The channel's rows with `seq > after_seq`, oldest `seq` first, at most `limit`
    /// (clamped 1..=[`APP_MESSAGE_LIMIT_MAX`]).
    async fn app_messages_after(
        &self,
        channel: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError>;

    /// The channel's newest `limit` rows with `id < before_id` (clamped
    /// 1..=[`APP_MESSAGE_LIMIT_MAX`]), in conversation order (id ascending) — the
    /// page behind the rows it already holds. A `before_id` at or below the
    /// channel's oldest row simply finds fewer.
    async fn app_messages_before(
        &self,
        channel: &str,
        before_id: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError>;

    /// The channel's newest `limit` rows (clamped 1..=[`APP_MESSAGE_LIMIT_MAX`]), in
    /// conversation order (id ascending).
    async fn app_messages_recent(
        &self,
        channel: &str,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError>;

    /// The highest `seq` of the channel, 0 when it has none.
    async fn app_max_seq(&self, channel: &str) -> Result<i64, StoreError>;
}
