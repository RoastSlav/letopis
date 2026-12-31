//! The Telegram side of the [`ChatGateway`] port: text, reply threading, images and
//! reactions, inline keyboards, edits and button-press answers over the Bot API.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::chat::{Button, ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::{ChatGateway, FileStore};

use super::api::{BotApi, inline_keyboard};
use super::{PLATFORM, channel_ref, html, reactions};
use crate::convert::{button_rows, render_answer_lines};

/// The longest text Telegram shows in a button-press notice.
const NOTICE_LIMIT: usize = 200;
/// The prefix of a Telegram interaction id (the router routes by it).
const INTERACTION_PREFIX: &str = "telegram:";

/// The keyboard of `buttons` in the rows `rows` asks for, with compact `callback_data`.
fn keyboard(buttons: &[Button], rows: &[usize]) -> serde_json::Value {
    let rows: Vec<Vec<(String, String)>> = button_rows(buttons, rows)
        .into_iter()
        .map(|row| {
            row.iter()
                .map(|b| (b.label.clone(), b.action.encode_compact()))
                .collect()
        })
        .collect();
    inline_keyboard(&rows)
}

/// The message text of an outbound: its answer lines when it has them, else its text.
fn text_of(message: &Outbound) -> String {
    if message.lines.is_empty() {
        message.text.clone()
    } else {
        render_answer_lines(&message.lines)
    }
}

/// One Telegram bot behind the [`ChatGateway`] port.
pub struct TelegramGateway {
    api: BotApi,
    /// The user's user id; `telegram:owner` resolves to it (a private chat's id is the user's).
    owner_id: i64,
    /// The file store image bytes come from, by SHA-256.
    files: Arc<dyn FileStore>,
}

impl TelegramGateway {
    /// A gateway for `api`, sending the user's proactive messages to `owner_id`.
    pub fn new(api: BotApi, owner_id: i64, files: Arc<dyn FileStore>) -> Self {
        Self {
            api,
            owner_id,
            files,
        }
    }

    /// The chat id of a `telegram:` ref: `telegram:owner` is the user's, any other is a number.
    fn chat_id(&self, target: &ChannelRef) -> Result<i64, ChatError> {
        if target.platform() != Some(PLATFORM) {
            return Err(ChatError::Refused(format!(
                "not a telegram channel: {}",
                target.0
            )));
        }
        if target.is_owner() {
            return Ok(self.owner_id);
        }
        target
            .local_id()
            .and_then(|id| id.parse::<i64>().ok())
            .ok_or_else(|| ChatError::Refused(format!("not a telegram chat id: {}", target.0)))
    }

    /// The message id of a ref, when it is a number.
    fn message_id(target: &MessageRef) -> Result<i64, ChatError> {
        target
            .id
            .parse::<i64>()
            .map_err(|_| ChatError::Refused(format!("not a telegram message id: {}", target.id)))
    }

    /// Sends each image after the text. A picture that is missing or refused is logged and
    /// skipped: the text is already out. Returns the last photo's message id.
    async fn send_images(
        &self,
        chat_id: i64,
        images: &[String],
    ) -> (Option<i64>, Option<ChatError>) {
        let mut last = None;
        let mut failure = None;
        for (i, sha) in images.iter().enumerate() {
            let bytes = match self.files.get(sha).await {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!(sha, error = %e, "image is not in the file store; dropped");
                    continue;
                }
            };
            match self
                .api
                .send_photo(chat_id, bytes, &format!("image-{i}.png"), None)
                .await
            {
                Ok(id) => last = Some(id),
                Err(e) => {
                    tracing::warn!(error = %e, "telegram: could not send a picture");
                    failure = Some(e);
                }
            }
        }
        (last, failure)
    }
}

#[async_trait]
impl ChatGateway for TelegramGateway {
    /// One message per part (split at 4096 UTF-16 units on line breaks, each part converted to
    /// HTML), the reply on the first and the buttons (an inline keyboard) on the last, then the
    /// pictures. The returned ref is the last message sent (the one holding the buttons, when
    /// there are any), on the resolved `telegram:<chat id>`.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for a 4xx other than 429 or an empty message;
    /// [`ChatError::Temporary`] for 429, 5xx and network failures. A failed picture does not
    /// fail a message whose text went out, nor does a failed part after the first.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        let chat_id = self.chat_id(&message.channel)?;
        let parts = html::to_parts(&text_of(&message));
        if parts.is_empty() && message.images.is_empty() {
            return Err(ChatError::Refused("empty message".to_string()));
        }
        if parts.is_empty() && !message.buttons.is_empty() {
            tracing::warn!("telegram: buttons need text; dropped from a picture-only message");
        }
        let markup =
            (!message.buttons.is_empty()).then(|| keyboard(&message.buttons, &message.button_rows));
        let reply_to = message.reply_to.as_ref().and_then(|r| {
            let id = r.id.parse::<i64>().ok();
            if id.is_none() {
                tracing::warn!("reply id is not a Telegram id; sending without the reply");
            }
            id
        });
        let mut first: Option<i64> = None;
        let mut last: Option<i64> = None;
        for (i, part) in parts.iter().enumerate() {
            let reply = if i == 0 { reply_to } else { None };
            let keys = if i + 1 == parts.len() {
                markup.clone()
            } else {
                None
            };
            match self.api.send_message(chat_id, part, reply, keys).await {
                Ok(id) => {
                    first = first.or(Some(id));
                    last = Some(id);
                }
                Err(e) if first.is_some() => {
                    // The ref becomes the first part's: the text was cut short.
                    last = first;
                    // Part 1 is out: an error now would make the caller fall back and
                    // send the whole text again.
                    tracing::warn!(error = %e, part = i + 1, of = parts.len(),
                        "telegram: a later part failed; the rest of the text is not sent");
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let (photo, failure) = self.send_images(chat_id, &message.images).await;
        let id = match (photo, last, failure) {
            // A card's ref is the message that holds its buttons, which an edit can reach.
            (Some(_), Some(id), _) if markup.is_some() => id,
            (Some(id), _, _) | (None, Some(id), _) => id,
            (None, None, Some(e)) => return Err(e),
            (None, None, None) => {
                return Err(ChatError::Refused("no message was sent".to_string()));
            }
        };
        Ok(MessageRef {
            channel: channel_ref(chat_id),
            id: id.to_string(),
        })
    }

    /// Edits a message. Empty text keeps the text and replaces only the buttons (an empty
    /// button list removes them); text replaces the text (HTML, the first part when it is
    /// longer than one message) and the buttons. "Message is not modified" is success.
    ///
    /// # Errors
    ///
    /// [`ChatError`] as for [`ChatGateway::send`].
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        let chat_id = self.chat_id(&target.channel)?;
        let message_id = Self::message_id(target)?;
        let markup = keyboard(&message.buttons, &message.button_rows);
        let parts = html::to_parts(&text_of(&message));
        let Some(first) = parts.first() else {
            return self
                .api
                .edit_message_reply_markup(chat_id, message_id, markup)
                .await;
        };
        if parts.len() > 1 {
            tracing::warn!("telegram: an edit is one message; only its first part is used");
        }
        self.api
            .edit_message_text(chat_id, message_id, first, markup)
            .await
    }

    /// Reacts with `emoji` when Telegram allows it (✅ becomes 👌, ⚠️ becomes 😢); another
    /// emoji sends no request. The reaction replaces the whole list on the message.
    ///
    /// # Errors
    ///
    /// [`ChatError`] as for [`ChatGateway::send`].
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        let Some(allowed) = reactions::allowed(emoji) else {
            tracing::debug!(emoji, "telegram: no such reaction; skipped");
            return Ok(());
        };
        let chat_id = self.chat_id(&target.channel)?;
        let message_id = Self::message_id(target)?;
        self.api
            .set_reaction(chat_id, message_id, Some(allowed))
            .await
    }

    /// Clears the reactions on the message (a Telegram bot's reaction list is replaced as a
    /// whole, and the bot only ever sets one).
    ///
    /// # Errors
    ///
    /// [`ChatError`] as for [`ChatGateway::send`].
    async fn unreact(&self, target: &MessageRef, _emoji: &str) -> Result<(), ChatError> {
        let chat_id = self.chat_id(&target.channel)?;
        let message_id = Self::message_id(target)?;
        self.api.set_reaction(chat_id, message_id, None).await
    }

    /// Answers a button press. Telegram has no ephemeral messages: a short plain answer (up to
    /// 200 characters, no buttons or pictures) shows as the press's notice; anything else is a
    /// normal message to `message.channel`, and the press is then answered with no text. An
    /// interaction with no callback id (no press to answer) just sends the message.
    ///
    /// # Errors
    ///
    /// [`ChatError`] as for [`ChatGateway::send`].
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        let callback = callback_id(interaction);
        let text = text_of(&message);
        let short = message.buttons.is_empty()
            && message.images.is_empty()
            && !text.trim().is_empty()
            && text.chars().count() <= NOTICE_LIMIT;
        if let (true, Some(id)) = (short, callback) {
            // A press answered too late ("query is too old") must not lose the answer.
            return match self.api.answer_callback_query(id, Some(&text)).await {
                Ok(()) => Ok(()),
                Err(e) => {
                    tracing::warn!(error = %e,
                        "telegram: the notice was refused; sending it as a message");
                    self.send(message).await.map(|_| ())
                }
            };
        }
        let sent = self.send(message).await.map(|_| ());
        if let Some(id) = callback
            && let Err(e) = self.api.answer_callback_query(id, None).await
        {
            tracing::warn!(error = %e, "telegram: could not answer the button press");
        }
        sent
    }

    /// Answers a button press with no text (stops the spinner); nothing to do without a
    /// callback id.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
        match callback_id(interaction) {
            Some(id) => self.api.answer_callback_query(id, None).await,
            None => Ok(()),
        }
    }
}

/// The callback query id inside an interaction id (`telegram:<id>`), when there is one.
fn callback_id(interaction: &InteractionRef) -> Option<&str> {
    let id = interaction
        .id
        .strip_prefix(INTERACTION_PREFIX)
        .unwrap_or(&interaction.id);
    (!id.is_empty()).then_some(id)
}
