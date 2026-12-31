//! The chat router: one [`ChatGateway`] over several platforms. Every call goes to the
//! gateway registered for the platform prefix of the channel (`discord:…`, `telegram:…`)
//! or, for interactions, of the interaction id.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::chat::{ChannelRef, InteractionRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::ChatGateway;

/// Dispatches [`ChatGateway`] calls by platform prefix.
#[derive(Default)]
pub struct ChatRouter {
    gateways: HashMap<String, Arc<dyn ChatGateway>>,
}

impl ChatRouter {
    /// A router with no platforms.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the gateway that serves `platform` (replacing an earlier one).
    #[must_use]
    pub fn with(mut self, platform: &str, gateway: Arc<dyn ChatGateway>) -> Self {
        self.gateways.insert(platform.to_string(), gateway);
        self
    }

    /// The gateway for the platform named by the prefix of `reference`.
    fn route(&self, reference: &str) -> Result<&Arc<dyn ChatGateway>, ChatError> {
        let platform = ChannelRef(reference.to_string());
        platform
            .platform()
            .and_then(|name| self.gateways.get(name))
            .ok_or_else(|| ChatError::Refused(format!("no chat platform serves {reference}")))
    }
}

#[async_trait]
impl ChatGateway for ChatRouter {
    async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
        self.route(&message.channel.0)?.send(message).await
    }

    async fn edit(&self, target: &MessageRef, message: Outbound) -> Result<(), ChatError> {
        self.route(&target.channel.0)?.edit(target, message).await
    }

    async fn react(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.route(&target.channel.0)?.react(target, emoji).await
    }

    async fn unreact(&self, target: &MessageRef, emoji: &str) -> Result<(), ChatError> {
        self.route(&target.channel.0)?.unreact(target, emoji).await
    }

    async fn respond(
        &self,
        interaction: &InteractionRef,
        message: Outbound,
    ) -> Result<(), ChatError> {
        self.route(&interaction.id)?
            .respond(interaction, message)
            .await
    }

    async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
        self.route(&interaction.id)?.acknowledge(interaction).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ports::AppOutbox;
    use letopis_testkit::{FakeClock, MemoryStore};
    use letopis_web::chat::AppChat;
    use std::sync::Mutex;

    /// A gateway that records which calls reached it.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
    }

    impl Fake {
        fn note(&self, what: &str, who: &str) {
            self.calls.lock().unwrap().push(format!("{what} {who}"));
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl ChatGateway for Fake {
        async fn send(&self, message: Outbound) -> Result<MessageRef, ChatError> {
            self.note("send", &message.channel.0);
            Ok(MessageRef {
                channel: message.channel,
                id: "1".into(),
            })
        }
        async fn edit(&self, target: &MessageRef, _: Outbound) -> Result<(), ChatError> {
            self.note("edit", &target.channel.0);
            Ok(())
        }
        async fn react(&self, target: &MessageRef, _: &str) -> Result<(), ChatError> {
            self.note("react", &target.channel.0);
            Ok(())
        }
        async fn unreact(&self, target: &MessageRef, _: &str) -> Result<(), ChatError> {
            self.note("unreact", &target.channel.0);
            Ok(())
        }
        async fn respond(
            &self,
            interaction: &InteractionRef,
            _: Outbound,
        ) -> Result<(), ChatError> {
            self.note("respond", &interaction.id);
            Ok(())
        }
        async fn acknowledge(&self, interaction: &InteractionRef) -> Result<(), ChatError> {
            self.note("acknowledge", &interaction.id);
            Ok(())
        }
    }

    fn message(channel: &str) -> MessageRef {
        MessageRef {
            channel: ChannelRef(channel.into()),
            id: "9".into(),
        }
    }

    fn interaction(id: &str) -> InteractionRef {
        InteractionRef {
            id: id.into(),
            token: "t".into(),
        }
    }

    fn router() -> (ChatRouter, Arc<Fake>, Arc<Fake>) {
        let discord = Arc::new(Fake::default());
        let telegram = Arc::new(Fake::default());
        let router = ChatRouter::new()
            .with("discord", discord.clone())
            .with("telegram", telegram.clone());
        (router, discord, telegram)
    }

    /// A send reaches the gateway of its channel's prefix, and only that one.
    #[tokio::test]
    async fn send_goes_to_the_gateway_of_the_prefix() {
        let (router, discord, telegram) = router();
        router
            .send(Outbound::text(ChannelRef("discord:owner".into()), "a"))
            .await
            .unwrap();
        router
            .send(Outbound::text(ChannelRef("telegram:7".into()), "b"))
            .await
            .unwrap();
        assert_eq!(discord.calls(), ["send discord:owner"]);
        assert_eq!(telegram.calls(), ["send telegram:7"]);
    }

    /// Edit, react and unreact follow the message's channel; respond and acknowledge follow
    /// the interaction id's prefix.
    #[tokio::test]
    async fn the_other_calls_route_by_their_ref() {
        let (router, discord, telegram) = router();
        let out = || Outbound::text(ChannelRef("x".into()), "t");
        router.edit(&message("telegram:1"), out()).await.unwrap();
        router.react(&message("discord:2"), "x").await.unwrap();
        router.unreact(&message("telegram:3"), "x").await.unwrap();
        router
            .respond(&interaction("discord:4"), out())
            .await
            .unwrap();
        router
            .acknowledge(&interaction("telegram:5"))
            .await
            .unwrap();
        assert_eq!(discord.calls(), ["react discord:2", "respond discord:4"]);
        assert_eq!(
            telegram.calls(),
            [
                "edit telegram:1",
                "unreact telegram:3",
                "acknowledge telegram:5"
            ]
        );
    }

    /// An unknown platform, a bare ref and an unprefixed interaction id are errors naming the ref.
    #[tokio::test]
    async fn unknown_or_unprefixed_refs_are_errors() {
        let (router, discord, telegram) = router();
        for channel in ["signal:1", "5001", "cli"] {
            let err = router
                .send(Outbound::text(ChannelRef(channel.into()), "a"))
                .await
                .unwrap_err();
            assert!(err.to_string().contains(channel), "{err}");
        }
        assert!(
            router
                .respond(
                    &interaction("777"),
                    Outbound::text(ChannelRef("x".into()), "")
                )
                .await
                .is_err()
        );
        assert!(router.acknowledge(&interaction("777")).await.is_err());
        assert!(discord.calls().is_empty() && telegram.calls().is_empty());
    }

    /// The app platform routes to its gateway; a platform that is not registered is
    /// refused, naming the ref.
    #[tokio::test]
    async fn the_app_platform_is_routed_and_unregistered_ones_are_refused() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FakeClock::new());
        let router = ChatRouter::new().with("app", Arc::new(AppChat::new(store.clone(), clock)));
        router
            .send(Outbound::text(ChannelRef::app("owner"), "a"))
            .await
            .unwrap();
        assert_eq!(
            store
                .app_messages_recent("app:owner", 10)
                .await
                .unwrap()
                .len(),
            1,
            "the app send stored a row"
        );
        for channel in ["signal:1", "discord:owner"] {
            let err = router
                .send(Outbound::text(ChannelRef(channel.into()), "a"))
                .await
                .unwrap_err();
            assert!(err.to_string().contains(channel), "{err}");
        }
    }
}
