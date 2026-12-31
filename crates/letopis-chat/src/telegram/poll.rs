//! The long-poll listener: `getUpdates` in a loop, the user's messages downloaded and handed
//! to the [`InboundHandler`]. A failed poll backs off and never advances the offset; the
//! offset is confirmed only after an update was handled (a restart may re-deliver one update).

use std::sync::Arc;
use std::time::Duration;

use letopis_core::chat::{ChannelRef, Inbound, InboundFile, InteractionRef};
use letopis_core::error::ChatError;
use letopis_core::ports::InboundHandler;

use super::MAX_FILE_BYTES;
use super::api::BotApi;
use super::commands::{CommandTable, HELLO, Slash};
use super::convert::{Media, Parsed, Press, parse, parse_callback};
use super::types::{CallbackQuery, Update};

/// Retry delays after a failed poll: doubling from `first` up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The delay after the first failure.
    pub first: Duration,
    /// The longest delay.
    pub max: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(1),
            max: Duration::from_secs(60),
        }
    }
}

impl Backoff {
    /// The delay that follows `current`: double, capped at `max`.
    #[must_use]
    pub fn next(&self, current: Duration) -> Duration {
        current.saturating_mul(2).min(self.max)
    }
}

/// The note after an oversize file.
const TOO_BIG: &str = "That file is over Telegram's 20 MB limit for bots, so I could not take it.";
/// The note when a file could not be fetched and there is no text to file instead.
const FETCH_FAILED: &str = "I couldn't fetch that file, try again.";

/// The notice for a press whose button can no longer be read or whose message is gone.
const STALE_BUTTON: &str = "That button is no longer valid.";

/// How long a handler may run before the first "typing" ping: a fast command shows
/// nothing.
const TYPING_AFTER: Duration = Duration::from_millis(500);
/// How often the "typing" state refreshes while the handler runs: Telegram shows it
/// for a few seconds only.
const TYPING_EVERY: Duration = Duration::from_secs(4);

/// Polls one bot for the user's messages.
pub struct TelegramPoller {
    api: BotApi,
    owner_id: i64,
    handler: Arc<dyn InboundHandler>,
    backoff: Backoff,
    /// The commands, read from `slash_commands()`.
    table: CommandTable,
    /// The next `offset` to ask for: the last handled update id + 1.
    offset: Option<i64>,
    /// The first "typing" ping waits this long into the handler.
    typing_after: Duration,
    /// The "typing" ping repeats this often while the handler runs.
    typing_every: Duration,
}

impl TelegramPoller {
    /// A poller for `api`; only `owner_id`'s private messages reach `handler`.
    pub fn new(api: BotApi, owner_id: i64, handler: Arc<dyn InboundHandler>) -> Self {
        Self {
            api,
            owner_id,
            handler,
            backoff: Backoff::default(),
            table: CommandTable::new(),
            offset: None,
            typing_after: TYPING_AFTER,
            typing_every: TYPING_EVERY,
        }
    }

    /// Replaces the backoff schedule (tests use short ones).
    #[must_use]
    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Replaces the "typing" timing (tests use short ones).
    #[must_use]
    pub fn with_typing_timing(mut self, after: Duration, every: Duration) -> Self {
        self.typing_after = after;
        self.typing_every = every;
        self
    }

    /// Polls until `shutdown` resolves. A failed poll waits and retries; the wait grows to the
    /// backoff's maximum and resets after a good poll.
    pub async fn run(mut self, shutdown: impl std::future::Future<Output = ()>) {
        tokio::pin!(shutdown);
        let mut delay = self.backoff.first;
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => {
                    tracing::info!("telegram: shutting down the poller");
                    return;
                }
                polled = self.poll_once() => match polled {
                    Ok(_) => delay = self.backoff.first,
                    Err(e) => {
                        tracing::warn!(error = %e, retry_in = ?delay, "telegram: poll failed");
                        tokio::select! {
                            () = &mut shutdown => return,
                            () = tokio::time::sleep(delay) => {}
                        }
                        delay = self.backoff.next(delay);
                    }
                }
            }
        }
    }

    /// One `getUpdates` call and the handling of what it returned; returns how many updates
    /// were handled.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the poll itself fails (the offset stays where it was).
    pub async fn poll_once(&mut self) -> Result<usize, ChatError> {
        let updates = self.api.get_updates(self.offset).await?;
        let count = updates.len();
        for raw in updates {
            // The id is read on its own, so an update that does not parse still moves the
            // offset past itself instead of blocking every later poll.
            let id = raw.get("update_id").and_then(serde_json::Value::as_i64);
            match serde_json::from_value::<Update>(raw) {
                Ok(update) => self.handle(update).await,
                Err(e) => tracing::warn!(error = %e, "telegram: skipping an unreadable update"),
            }
            if let Some(id) = id {
                self.offset = Some(id + 1);
            }
        }
        Ok(count)
    }

    /// One update: the user's message goes on to the handler, the rest is dropped.
    async fn handle(&self, update: Update) {
        if let Some(query) = update.callback_query {
            self.handle_press(&query).await;
            return;
        }
        let Some(message) = update.message else {
            tracing::debug!("telegram: ignoring an update that is not a message");
            return;
        };
        let Some(parsed) = parse(&message, self.owner_id) else {
            return;
        };
        let Parsed {
            channel,
            message,
            text,
            at,
            media,
        } = parsed;
        // A command is checked and parsed on the trimmed text: a leading
        // space does not hide it. A text that is not a command is filed as sent.
        let trimmed = text.trim_start();
        if media.is_empty() && trimmed.starts_with('/') {
            match self.table.parse(trimmed) {
                Slash::Command(command) => {
                    let token = channel.local_id().unwrap_or_default().to_string();
                    let chat_id = typing_chat_id(&channel);
                    self.run_with_typing(
                        chat_id,
                        self.handler.handle(Inbound::Command {
                            channel,
                            command,
                            interaction: InteractionRef {
                                id: "telegram:".to_string(),
                                token,
                            },
                        }),
                    )
                    .await;
                    return;
                }
                Slash::Usage(line) => return self.notify(&channel.0, &line).await,
                Slash::Hello => return self.notify(&channel.0, HELLO).await,
                // Not a command of ours: filed like any message.
                Slash::Plain => {}
            }
        }
        let (files, failed) = self.download_all(&channel.0, &media).await;
        if text.trim().is_empty() && files.is_empty() {
            if failed {
                self.notify(&channel.0, FETCH_FAILED).await;
            }
            return;
        }
        self.handler
            .handle(Inbound::Message {
                channel,
                message,
                text,
                files,
                at,
            })
            .await;
    }

    /// A button press: the user's valid one goes to the handler; a stale one is answered with a
    /// notice so the spinner stops.
    async fn handle_press(&self, query: &CallbackQuery) {
        match parse_callback(query, self.owner_id) {
            Press::Ignore => {}
            Press::Invalid { id } => {
                if let Err(e) = self
                    .api
                    .answer_callback_query(&id, Some(STALE_BUTTON))
                    .await
                {
                    tracing::warn!(error = %e, "telegram: could not answer a stale button");
                }
            }
            Press::Button(event) => {
                let chat_id = match &event {
                    Inbound::Button { channel, .. } => typing_chat_id(channel),
                    _ => None,
                };
                self.run_with_typing(chat_id, self.handler.handle(event))
                    .await;
            }
        }
    }

    /// Downloads every file that fits the limit. An oversize file gets one short refusal in the
    /// chat and no `getFile`; a failed download is logged and skipped.
    async fn download_all(&self, channel: &str, media: &[Media]) -> (Vec<InboundFile>, bool) {
        let mut files = Vec::new();
        let mut failed = false;
        for item in media {
            if item.size.is_some_and(|size| size > MAX_FILE_BYTES) {
                tracing::warn!("telegram: a file is over the 20 MB limit; refused");
                self.notify(channel, TOO_BIG).await;
                continue;
            }
            match self.download(item).await {
                Ok(file) => files.push(file),
                Err(e) => {
                    tracing::warn!(error = %e, "telegram: could not download a file");
                    failed = true;
                }
            }
        }
        (files, failed)
    }

    /// `getFile` then the download.
    async fn download(&self, item: &Media) -> Result<InboundFile, ChatError> {
        let path = self.api.get_file(&item.file_id).await?;
        let bytes = self.api.download(&path).await?;
        Ok(InboundFile {
            name: Some(item.name.clone()),
            mime: item.mime.clone(),
            bytes,
            voice: item.voice,
            duration_secs: item.duration_secs,
        })
    }

    /// Tells the user something short. A failure to tell is logged.
    async fn notify(&self, channel: &str, text: &str) {
        let Some(chat_id) = channel
            .strip_prefix("telegram:")
            .and_then(|id| id.parse::<i64>().ok())
        else {
            return;
        };
        if let Err(e) = self.api.send_plain(chat_id, text).await {
            tracing::warn!(error = %e, "telegram: could not send a notice");
        }
    }

    /// Runs `work` while Telegram shows the "typing…" state: the first ping after
    /// [`TYPING_AFTER`] (or the configured delay), then every `every` while it runs.
    /// The handler is polled first and never dropped before it ends; the ping loop
    /// never ends by itself, so a failed send is debug-logged and the next one goes
    /// on, and a hung send is dropped when the handler returns. Neither delays the
    /// handler. No chat id means no typing.
    async fn run_with_typing(
        &self,
        chat_id: Option<i64>,
        work: impl std::future::Future<Output = ()>,
    ) {
        let Some(chat_id) = chat_id else {
            work.await;
            return;
        };
        let api = self.api.clone();
        let after = self.typing_after;
        let every = self.typing_every;
        let typing = async {
            tokio::time::sleep(after).await;
            loop {
                if let Err(e) = api.send_typing(chat_id).await {
                    tracing::debug!(error = %e, "telegram: could not show typing");
                }
                tokio::time::sleep(every).await;
            }
        };
        tokio::pin!(work);
        tokio::pin!(typing);
        tokio::select! {
            biased;
            () = &mut work => {}
            () = &mut typing => {}
        }
    }
}

/// The chat id a `telegram:` channel names, with the parse [`Self::notify`] does; `None`
/// when the ref does not parse, which means no typing.
fn typing_chat_id(channel: &ChannelRef) -> Option<i64> {
    channel
        .0
        .strip_prefix("telegram:")
        .and_then(|id| id.parse::<i64>().ok())
}
