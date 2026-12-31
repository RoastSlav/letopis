//! The app chat's [`ChatGateway`]: every receipt, answer, card and edit the
//! hub says becomes one row of the web chat's outbox, and the page reads
//! those rows. Nothing about a platform lives here: an interaction's channel is
//! `ChannelRef::app(&interaction.token)`, exactly Telegram's shape.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::{ChatError, StoreError};
use letopis_core::ports::{AppDirection, AppOutbox, ChatGateway, Clock, NewAppMessage};

use crate::chat::validate_channel;

/// Sends and edits through the web chat's outbox: `send` writes one `Out` row, `edit`
/// replaces a row's text and buttons (an empty text keeps the old text and spends the
/// buttons), reactions ride the row, `respond` is an `Out` row in the interaction's
/// channel and `acknowledge` stores nothing — a web page never shows "interaction
/// failed".
pub struct AppChat {
    outbox: Arc<dyn AppOutbox>,
    clock: Arc<dyn Clock>,
}

impl AppChat {
    /// A gateway over the outbox and the clock (the row's time, rule R14).
    pub fn new(outbox: Arc<dyn AppOutbox>, clock: Arc<dyn Clock>) -> Self {
        Self { outbox, clock }
    }

    /// Writes one `Out` row of `message` into its channel. `button_rows` is ignored — the
    /// page lays the buttons out itself. A store failure is temporary.
    async fn out_row(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        let reply_to = message
            .reply_to
            .as_ref()
            .filter(|reply| reply.channel == message.channel)
            .and_then(|reply| reply.id.parse::<i64>().ok());
        let added = self
            .outbox
            .add_app_message(
                NewAppMessage {
                    channel: message.channel,
                    direction: AppDirection::Out,
                    text: message.text,
                    buttons: message.buttons,
                    lines: message.lines,
                    images: message.images,
                    reply_to,
                },
                self.clock.now(),
            )
            .await
            .map_err(temporary)?;
        Ok(MessageRef {
            channel: added.channel,
            id: added.id.to_string(),
        })
    }

    /// The reaction on `target`: an unknown or unparsable id is refused, any other
    /// store failure is temporary.
    async fn reaction(&self, target: &MessageRef, emoji: &str, on: bool) -> Result<(), ChatError> {
        let id = target
            .id
            .parse::<i64>()
            .map_err(|_| ChatError::Refused(format!("no app message {}", target.id)))?;
        self.outbox
            .set_app_reaction(id, emoji, on, self.clock.now())
            .await
            .map_err(|e| match e {
                StoreError::NotFound(_) => {
                    ChatError::Refused(format!("no app message {}", target.id))
                }
                other => temporary(other),
            })
    }
}

/// A store failure behind the gateway is worth retrying.
fn temporary(error: StoreError) -> ChatError {
    ChatError::Temporary(error.to_string())
}

#[async_trait]
impl ChatGateway for AppChat {
    /// One `Out` row with the text, buttons, lines, images and the reply; `button_rows`
    /// is ignored (the page lays the buttons out). A non-app channel, an empty message
    /// (text, lines and images all empty) is refused.
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        validate_channel(&message.channel, |channel| {
            ChatError::Refused(format!("not an app channel: {channel}"))
        })?;
        if message.text.is_empty() && message.lines.is_empty() && message.images.is_empty() {
            return Err(ChatError::Refused("empty message".to_string()));
        }
        self.out_row(message).await
    }

    /// Replaces the row's text and buttons: an empty text keeps the old text and spends
    /// the buttons (`message.buttons` is always replaced). `message.lines` is ignored —
    /// no engine caller sets lines on an edit; a replaced text clears the stored lines.
    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        let id = target
            .id
            .parse::<i64>()
            .map_err(|_| ChatError::Refused(format!("no app message {}", target.id)))?;
        let text = (!message.text.is_empty()).then_some(message.text.as_str());
        self.outbox
            .edit_app_message(id, text, &message.buttons, self.clock.now())
            .await
            .map_err(|e| match e {
                StoreError::NotFound(_) => {
                    ChatError::Refused(format!("no app message {}", target.id))
                }
                other => temporary(other),
            })
    }

    /// The reaction on the message (`set_app_reaction`, once: no duplicates).
    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.reaction(target, emoji, true).await
    }

    /// The reaction off the message.
    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.reaction(target, emoji, false).await
    }

    /// The answer is a normal `Out` row in the channel `ChannelRef::app(&interaction.token)`
    /// (Discord's "ephemeral" has no meaning here), with the same validation as `send`.
    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        let channel = ChannelRef::app(&interaction.token);
        validate_channel(&channel, |channel| {
            ChatError::Refused(format!("not an app channel: {channel}"))
        })?;
        if message.text.is_empty() && message.lines.is_empty() && message.images.is_empty() {
            return Err(ChatError::Refused("empty message".to_string()));
        }
        self.out_row(message).await?;
        Ok(())
    }

    /// Nothing stored: a web page never shows "interaction failed".
    async fn acknowledge(&self, _interaction: &InteractionRef) -> Result<(), ChatError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::chat::{AnswerLine, Button, ButtonAction, CardAction, LineKind};
    use letopis_core::ids::ItemId;
    use letopis_testkit::{FakeClock, MemoryStore};

    /// The gateway over a memory store and a fake clock.
    fn gateway() -> (Arc<MemoryStore>, AppChat) {
        let store = Arc::new(MemoryStore::new());
        let chat = AppChat::new(store.clone(), Arc::new(FakeClock::new()));
        (store, chat)
    }

    fn app_outbound(text: &str) -> Outbound {
        Outbound::text(ChannelRef::app("owner"), text)
    }

    /// One button on `item`: the row's buttons.
    fn one_button(item: ItemId) -> Vec<Button> {
        vec![Button {
            label: "Done".to_string(),
            action: ButtonAction::Card {
                item,
                action: CardAction::Done,
            },
        }]
    }

    /// `send` writes one `Out` row with the text, buttons, lines and the reply id.
    #[tokio::test]
    async fn send_stores_an_out_row_with_buttons_and_lines() {
        let (store, chat) = gateway();
        let mut message = app_outbound("saved");
        let item = ItemId::new();
        message.buttons = one_button(item);
        message.lines = vec![AnswerLine {
            kind: LineKind::Stored,
            text: "the bike is in the garage".to_string(),
        }];
        message.reply_to = Some(MessageRef {
            channel: ChannelRef::app("owner"),
            id: "7".to_string(),
        });
        let sent = chat.send(message).await.unwrap();
        assert_eq!(sent.channel, ChannelRef::app("owner"));
        assert!(
            sent.id.parse::<i64>().is_ok(),
            "the id is the row's: {}",
            sent.id
        );
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows.len(), 1, "one row");
        let row = &rows[0];
        assert_eq!(row.direction, AppDirection::Out);
        assert_eq!(row.text, "saved");
        assert_eq!(row.buttons, one_button(item));
        assert_eq!(row.lines.len(), 1);
        assert_eq!(row.reply_to, Some(7));
    }

    /// A foreign or malformed channel is refused, nothing stored.
    #[tokio::test]
    async fn send_refuses_a_foreign_or_malformed_channel() {
        let (store, chat) = gateway();
        for channel in ["discord:owner", "cli", "app:"] {
            let err = chat
                .send(Outbound::text(ChannelRef(channel.to_string()), "a"))
                .await
                .unwrap_err();
            assert!(
                matches!(err, ChatError::Refused(_))
                    && err.to_string().contains("not an app channel"),
                "{err}"
            );
        }
        assert!(
            store
                .app_messages_recent("app:owner", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Empty text, lines and images together is refused; an image-only and a lines-only
    /// message are both stored.
    #[tokio::test]
    async fn send_refuses_an_empty_message_but_takes_an_image_only_one_and_a_lines_only_one() {
        let (store, chat) = gateway();
        let err = chat.send(app_outbound("")).await.unwrap_err();
        assert!(
            matches!(err, ChatError::Refused(_)) && err.to_string() == "refused: empty message"
        );
        let mut image_only = app_outbound("");
        image_only.images = vec!["abc".to_string()];
        chat.send(image_only).await.unwrap();
        let mut lines_only = app_outbound("");
        lines_only.lines = vec![AnswerLine {
            kind: LineKind::Estimate,
            text: "about 15 €".to_string(),
        }];
        chat.send(lines_only).await.unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows.len(), 2, "the two non-empty messages");
    }

    /// An empty-text edit keeps the text and spends the buttons.
    #[tokio::test]
    async fn edit_with_empty_text_keeps_the_text_and_spends_the_buttons() {
        let (store, chat) = gateway();
        let item = ItemId::new();
        let mut message = app_outbound("the card");
        message.buttons = one_button(item);
        let sent = chat.send(message).await.unwrap();
        chat.edit(&sent, Outbound::text(ChannelRef::app("owner"), ""))
            .await
            .unwrap();
        let row = store
            .app_message(sent.id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.text, "the card", "the text stays");
        assert!(row.buttons.is_empty(), "the buttons are spent");
    }

    /// A replaced text replaces the text, clears the stored lines and takes the new buttons.
    #[tokio::test]
    async fn edit_with_text_replaces_it() {
        let (store, chat) = gateway();
        let item = ItemId::new();
        let mut message = app_outbound("old");
        message.lines = vec![AnswerLine {
            kind: LineKind::Stored,
            text: "a line".to_string(),
        }];
        let sent = chat.send(message).await.unwrap();
        let mut edit = Outbound::text(ChannelRef::app("owner"), "new");
        edit.buttons = one_button(item);
        chat.edit(&sent, edit).await.unwrap();
        let row = store
            .app_message(sent.id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.text, "new");
        assert!(row.lines.is_empty(), "the stored lines go");
        assert_eq!(row.buttons, one_button(item));
    }

    /// react puts the emoji on, unreact takes it off; the set is what the page shows.
    #[tokio::test]
    async fn react_and_unreact_change_the_reaction_set() {
        let (store, chat) = gateway();
        let sent = chat.send(app_outbound("a")).await.unwrap();
        chat.react(&sent, "👀").await.unwrap();
        let row = store
            .app_message(sent.id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.reactions, vec!["👀".to_string()]);
        chat.unreact(&sent, "👀").await.unwrap();
        let row = store
            .app_message(sent.id.parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(row.reactions.is_empty(), "the reaction is off");
    }

    /// `respond` lands in the interaction's channel (`app:<token>`), as an `Out` row.
    #[tokio::test]
    async fn respond_lands_in_the_interactions_channel() {
        let (store, chat) = gateway();
        chat.respond(
            &InteractionRef {
                id: "app:".to_string(),
                token: "owner".to_string(),
            },
            app_outbound("the answer"),
        )
        .await
        .unwrap();
        let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].direction, AppDirection::Out);
        assert_eq!(rows[0].text, "the answer");
    }

    /// `acknowledge` stores nothing.
    #[tokio::test]
    async fn acknowledge_stores_nothing() {
        let (store, chat) = gateway();
        chat.acknowledge(&InteractionRef {
            id: "app:".to_string(),
            token: "owner".to_string(),
        })
        .await
        .unwrap();
        assert!(
            store
                .app_messages_recent("app:owner", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// An unknown message id is refused, not panicked — on edit, react and unreact.
    #[tokio::test]
    async fn an_unknown_message_is_refused_not_panicked() {
        let (_store, chat) = gateway();
        let unknown = MessageRef {
            channel: ChannelRef::app("owner"),
            id: "999999".to_string(),
        };
        assert!(matches!(
            chat.edit(&unknown, Outbound::text(ChannelRef::app("owner"), "x"))
                .await
                .unwrap_err(),
            ChatError::Refused(_)
        ));
        assert!(matches!(
            chat.react(&unknown, "👀").await.unwrap_err(),
            ChatError::Refused(_)
        ));
        assert!(matches!(
            chat.unreact(&unknown, "👀").await.unwrap_err(),
            ChatError::Refused(_)
        ));
    }
}
