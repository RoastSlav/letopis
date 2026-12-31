//! The Discord side of the [`ChatGateway`] port: sends, edits, reactions and
//! interaction answers over twilight HTTP.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::{ChatGateway, FileStore};
use twilight_http::{Client, error::ErrorType, request::channel::reaction::RequestReactionType};
use twilight_model::{
    channel::message::{AllowedMentions, MessageFlags},
    http::{
        attachment::Attachment as HttpAttachment,
        interaction::{InteractionResponse, InteractionResponseData, InteractionResponseType},
    },
    id::{
        Id,
        marker::{ApplicationMarker, ChannelMarker, UserMarker},
    },
};

use crate::convert::{
    PLATFORM, button_components_in_rows, channel_ref, reply_target, split_outbound,
};

/// No mention is ever parsed from a message we send: text from outside (a plugin's notice)
/// cannot ping `@everyone` or a user. Letopis writes only to the user, so nothing is lost.
static NO_MENTIONS: AllowedMentions = AllowedMentions {
    parse: Vec::new(),
    replied_user: false,
    roles: Vec::new(),
    users: Vec::new(),
};

/// The gateway: one Discord application behind the [`ChatGateway`] port.
pub struct DiscordGateway {
    http: Arc<Client>,
    /// The file store `send` fetches image bytes from, by SHA-256.
    files: Arc<dyn FileStore>,
    /// The user's Discord user id. A proactive message aimed at it (the morning
    /// message) goes to the user's DM channel, resolved once and cached.
    owner_id: u64,
    /// The application id, fetched on the first answer and kept (answering needs it).
    app_id: tokio::sync::OnceCell<Id<ApplicationMarker>>,
    /// The user's DM channel id, fetched on the first message aimed at the user's
    /// user id and kept (proactive messages need it).
    dm_channel: tokio::sync::OnceCell<Id<ChannelMarker>>,
}

impl DiscordGateway {
    /// A gateway for the bot `token` and the user `owner_id`, fetching image
    /// bytes from `files`.
    pub fn connect(token: &str, files: Arc<dyn FileStore>, owner_id: u64) -> Self {
        Self {
            http: Arc::new(Client::new(token.to_string())),
            files,
            owner_id,
            app_id: tokio::sync::OnceCell::new(),
            dm_channel: tokio::sync::OnceCell::new(),
        }
    }

    /// The application id, fetched once from Discord and cached.
    ///
    /// # Errors
    ///
    /// [`ChatError::Temporary`] when the request fails.
    async fn application_id(&self) -> Result<Id<ApplicationMarker>, ChatError> {
        self.app_id
            .get_or_try_init(|| async {
                self.http
                    .current_user_application()
                    .await
                    .map_err(chat_error)?
                    .model()
                    .await
                    .map(|app| app.id)
                    .map_err(|e| ChatError::Temporary(e.to_string()))
            })
            .await
            .copied()
    }

    /// The user's DM channel, fetched once from Discord and cached. A proactive
    /// message aimed at the user's user id (the morning message) needs a
    /// channel id, and Discord's create-message only accepts one; the DM channel is
    /// created (or returned) for the user's user id.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] when the user id is not a usable user id;
    /// [`ChatError::Temporary`] when the request fails.
    async fn owner_dm_channel(&self) -> Result<Id<ChannelMarker>, ChatError> {
        self.dm_channel
            .get_or_try_init(|| async {
                let recipient = Id::<UserMarker>::try_from(self.owner_id)
                    .map_err(|_| ChatError::Refused("the owner id is zero".to_string()))?;
                self.http
                    .create_private_channel(recipient)
                    .await
                    .map_err(chat_error)?
                    .model()
                    .await
                    .map(|channel| channel.id)
                    .map_err(|e| ChatError::Temporary(e.to_string()))
            })
            .await
            .copied()
    }

    /// The channel an outbound message goes to: `discord:owner` resolves to the
    /// owner's DM channel (once, then cached); `discord:<id>` is a channel id and
    /// is used as it is; any other ref is refused.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn target_channel(&self, target: &ChannelRef) -> Result<Id<ChannelMarker>, ChatError> {
        let local = local_id(&target.0)?;
        if dm_target(local) {
            self.owner_dm_channel().await
        } else {
            snowflake(local)
        }
    }

    /// The images as upload attachments: bytes from the file store, names from
    /// their order. An image that is not in the store is dropped with a warning
    /// (a missing picture must not lose the message).
    async fn image_attachments(&self, images: &[String]) -> Result<Vec<HttpAttachment>, ChatError> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<HttpAttachment> = Vec::with_capacity(images.len());
        for (i, sha) in images.iter().enumerate() {
            match self.files.get(sha).await {
                Ok(bytes) => out.push(HttpAttachment::from_bytes(
                    format!("image-{i}.png"),
                    bytes,
                    i as u64,
                )),
                Err(e) => {
                    tracing::warn!(sha, error = %e, "image is not in the file store; dropped")
                }
            }
        }
        Ok(out)
    }
}

#[async_trait]
impl ChatGateway for DiscordGateway {
    /// Creates one message per part (the text split at the limit on line
    /// breaks), the buttons on the first part and the images on the last.
    /// A target that is the user's user id goes to the user's DM channel
    /// (resolved once, then cached); any other target is used as it is.
    /// Returns the ref of the last message sent.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright or an empty
    /// message; [`ChatError::Temporary`] for anything worth retrying.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        let channel = self.target_channel(&message.channel).await?;
        let mut parts = split_outbound(&message);
        if parts.is_empty() {
            if message.buttons.is_empty() && message.images.is_empty() {
                return Err(ChatError::Refused("empty message".to_string()));
            }
            parts.push(String::new());
        }
        let components = button_components_in_rows(&message.buttons, &message.button_rows);
        let files = self.image_attachments(&message.images).await?;
        let last = parts.len() - 1;
        let mut sent: Option<MessageRef> = None;
        for (i, part) in parts.iter().enumerate() {
            let mut request = self
                .http
                .create_message(channel)
                .content(part)
                .allowed_mentions(Some(&NO_MENTIONS));
            if i == 0 {
                if !components.is_empty() {
                    request = request.components(&components);
                }
                if let Some(reply) = reply_target(&message) {
                    request = request.reply(reply);
                }
            }
            if i == last && !files.is_empty() {
                request = request.attachments(&files);
            }
            let model = request
                .await
                .map_err(chat_error)?
                .model()
                .await
                .map_err(|e| ChatError::Temporary(e.to_string()))?;
            sent = Some(MessageRef {
                channel: channel_ref(channel.get()),
                id: model.id.get().to_string(),
            });
        }
        // The loop ran at least once: `parts` is never empty here.
        sent.ok_or_else(|| ChatError::Refused("no message was sent".to_string()))
    }

    /// Replaces the message's text and buttons (the undo flow uses it to drop
    /// the buttons off a receipt). Empty text keeps the message's text and only
    /// re-lays the buttons.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        let channel = snowflake(local_id(&target.channel.0)?)?;
        let id = snowflake(&target.id)?;
        let components = button_components_in_rows(&message.buttons, &message.button_rows);
        let mut request = self
            .http
            .update_message(channel, id)
            .allowed_mentions(Some(&NO_MENTIONS));
        // Empty text means "keep the message's text" (the undo flow uses it to
        // drop the buttons off a receipt); the components are always set, so an
        // empty list removes the buttons.
        if !message.text.is_empty() {
            request = request.content(Some(&message.text));
        }
        request = request.components(Some(&components));
        request.await.map_err(chat_error)?;
        Ok(())
    }

    /// Adds a reaction (the quick "saved" reaction on the user's message).
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        let channel = snowflake(local_id(&target.channel.0)?)?;
        let id = snowflake(&target.id)?;
        self.http
            .create_reaction(channel, id, &RequestReactionType::Unicode { name: emoji })
            .await
            .map_err(chat_error)?;
        Ok(())
    }

    /// Removes the bot's own reaction from a message (the watching 👀 goes off
    /// when the capture's work ends).
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        let channel = snowflake(local_id(&target.channel.0)?)?;
        let id = snowflake(&target.id)?;
        self.http
            .delete_current_user_reaction(
                channel,
                id,
                &RequestReactionType::Unicode { name: emoji },
            )
            .await
            .map_err(chat_error)?;
        Ok(())
    }

    /// Answers a command or a button press with an ephemeral message: only the
    /// owner sees it, and the original message stays as it was.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        let app = self.application_id().await?;
        let id = snowflake(local_id(&interaction.id)?)?;
        let components = button_components_in_rows(&message.buttons, &message.button_rows);
        let data = InteractionResponseData {
            allowed_mentions: Some(NO_MENTIONS.clone()),
            attachments: None,
            choices: None,
            components: (!components.is_empty()).then_some(components),
            content: Some(message.text),
            custom_id: None,
            embeds: None,
            flags: Some(MessageFlags::EPHEMERAL),
            title: None,
            tts: None,
            poll: None,
        };
        let response = InteractionResponse {
            kind: InteractionResponseType::ChannelMessageWithSource,
            data: Some(data),
        };
        self.http
            .interaction(app)
            .create_response(id, &interaction.token, &response)
            .await
            .map_err(chat_error)?;
        Ok(())
    }

    /// Acknowledges a button press whose follow-up goes elsewhere:
    /// Discord's DEFERRED_UPDATE_MESSAGE (type 6), valid for component interactions —
    /// the press stops showing as failed while the hub edits the card's message.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] for an id Discord rejects outright;
    /// [`ChatError::Temporary`] for anything worth retrying.
    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
        let app = self.application_id().await?;
        let id = snowflake(local_id(&interaction.id)?)?;
        let response = InteractionResponse {
            kind: InteractionResponseType::DeferredUpdateMessage,
            data: None,
        };
        self.http
            .interaction(app)
            .create_response(id, &interaction.token, &response)
            .await
            .map_err(chat_error)?;
        Ok(())
    }
}

/// A Discord snowflake as twilight's `Id`, checked: `"0"` (which `Id::new`
/// panics on) and non-numbers are refused with the same message as a bad id
/// gets today — one bad stored ref fails one send, not the chat task.
fn snowflake<T>(value: &str) -> Result<Id<T>, ChatError> {
    match value.parse::<u64>().ok().and_then(Id::new_checked) {
        Some(id) => Ok(id),
        None => {
            tracing::error!(id = value, "refused an invalid Discord id");
            Err(ChatError::Refused(format!("{value} is not a Discord id")))
        }
    }
}

/// The Discord-local part of a `discord:<id>` ref (a channel, a message's channel or an
/// interaction id). Anything else is refused, naming the ref.
fn local_id(reference: &str) -> Result<&str, ChatError> {
    reference
        .strip_prefix(PLATFORM)
        .and_then(|rest| rest.strip_prefix(':'))
        .ok_or_else(|| ChatError::Refused(format!("{reference} is not a Discord ref")))
}

/// Whether the Discord-local `target` is the user marker (`discord:owner`) rather than a
/// channel id: a proactive message aimed at it goes to the user's DM channel
/// ([`DiscordGateway::owner_dm_channel`]).
fn dm_target(local: &str) -> bool {
    local == "owner"
}

/// A twilight HTTP error as a [`ChatError`]: a 4xx from the API is refused
/// (unknown channel, missing permission…), everything else is temporary.
fn chat_error(error: twilight_http::Error) -> ChatError {
    match error.kind() {
        ErrorType::Response { status, .. } if status.get() >= 400 && status.get() < 500 => {
            ChatError::Refused(error.to_string())
        }
        _ => ChatError::Temporary(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use twilight_model::id::marker::MessageMarker;

    /// Every outgoing message carries an allowed-mentions list that parses nothing.
    #[test]
    fn outgoing_messages_allow_no_mentions() {
        assert!(NO_MENTIONS.parse.is_empty());
        assert!(NO_MENTIONS.users.is_empty() && NO_MENTIONS.roles.is_empty());
        assert!(!NO_MENTIONS.replied_user);
    }

    /// A stored id is checked, never panicked on: `"0"` (twilight's `Id::new`
    /// panics on it) and a non-number are refused, a real snowflake is accepted.
    #[test]
    fn snowflake_refuses_zero_and_non_numbers() {
        assert!(matches!(
            snowflake::<MessageMarker>("0"),
            Err(ChatError::Refused(_))
        ));
        assert!(matches!(
            snowflake::<MessageMarker>("abc"),
            Err(ChatError::Refused(_))
        ));
        assert_eq!(snowflake::<MessageMarker>("123").unwrap().get(), 123);
    }

    /// The DM decision is pure and testable offline: `discord:owner` is the DM
    /// target; a channel id is used as it is; a ref of another platform or a bare
    /// id is refused. The HTTP call behind it needs a live Discord and is not
    /// tested here.
    #[test]
    fn owner_ref_is_the_dm_target_and_other_platforms_are_refused() {
        let owner = ChannelRef::owner("discord");
        assert!(
            dm_target(local_id(&owner.0).unwrap()),
            "discord:owner is the DM"
        );
        let channel = ChannelRef::on("discord", "999");
        assert!(!dm_target(local_id(&channel.0).unwrap()));
        for bad in ["telegram:1", "999", "discordx:1", ""] {
            let err = local_id(bad).unwrap_err();
            assert!(
                matches!(&err, ChatError::Refused(m) if m.contains(bad)),
                "{bad}: {err}"
            );
        }
    }

    /// An interaction id is prefixed too; the prefix is stripped before the id is used.
    #[test]
    fn interaction_ids_need_the_prefix() {
        assert_eq!(local_id("discord:777").unwrap(), "777");
        assert!(local_id("777").is_err());
    }
}
