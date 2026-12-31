//! The app platform's wiring: the router decision over the three flags,
//! the `app` gateway registered when `[web]` is configured, and nothing registered
//! without it. No database: the memory store and a fake clock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::civil::Time;
use jiff::tz::TimeZone;
use letopis_config::{
    Answer, Attention, Budget, Config, Database, Discord, Dreaming, Embeddings, General, Pricing,
    Provider, ReasoningBudget, ReasoningStyle, Roles, Schedule, Secret, Speech, Vault,
};
use letopis_core::chat::{ChannelRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::{AppOutbox, ChatGateway};
use letopis_hub::app_chat::{wants_chat_router, with_app_platform};
use letopis_hub::chat_router::ChatRouter;
use letopis_testkit::{FakeClock, MemoryStore};

/// A config with `[web]` when `web` is set; the rest is the build test's literal.
fn config(web: bool) -> Config {
    let mut providers = BTreeMap::new();
    providers.insert(
        "qwen".to_string(),
        Provider::OpenAi {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            api_key: None,
            model: "qwen4-35b-a3b".to_string(),
            local: true,
            trusted: true,
            reasoning: ReasoningStyle::Qwen,
            vision: true,
            timeout_secs: 30,
        },
    );
    let mut reasoning = BTreeMap::new();
    reasoning.insert(
        "check".to_string(),
        ReasoningBudget {
            max_output_tokens: 6000,
            timeout_secs: 300,
        },
    );
    Config {
        general: General {
            time_zone: TimeZone::get("Europe/Sofia").unwrap(),
            data_dir: std::path::PathBuf::from("/data"),
        },
        database: Database {
            url: Secret::new("postgres://letopis@db/letopis"),
        },
        channels: letopis_config::Channels::default(),
        telegram: None,
        discord: Discord {
            token: Secret::new("not-a-real-token"),
            owner_id: 1,
        },
        ntfy: None,
        api: None,
        web: web.then(|| letopis_config::Web {
            listen: "127.0.0.1:8791".parse().unwrap(),
        }),
        plugins: letopis_config::Plugins::default(),
        collector: letopis_config::Collector::default(),
        vault: Vault {
            dir: std::path::PathBuf::from("/data/vault"),
        },
        speech: Speech {
            url: "http://127.0.0.1:9/v1/audio/transcriptions".to_string(),
            model: "whisper-large-v3-turbo".to_string(),
            api_key: None,
        },
        embeddings: Some(Embeddings {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            model: "embeddinggemma-300m".to_string(),
            api_key: None,
        }),
        providers,
        roles: Roles {
            quick_pass: vec!["qwen".to_string()],
            check: vec!["qwen".to_string()],
            chat: vec!["qwen".to_string()],
            vision: vec!["qwen".to_string()],
            tidy: vec!["qwen".to_string()],
            grader: vec!["qwen".to_string()],
            rerank: vec![],
            mentions: vec![],
        },
        reasoning,
        schedule: Schedule {
            morning: Time::new(8, 30, 0, 0).unwrap(),
            morning_on_first_message: true,
            evening_review: Time::new(19, 0, 0, 0).unwrap(),
        },
        dreaming: Dreaming {
            quiet_start: Time::new(1, 0, 0, 0).unwrap(),
            quiet_end: Time::new(6, 0, 0, 0).unwrap(),
            enabled: true,
            max_model_calls: 20,
            max_minutes: 60,
        },
        pricing: Pricing::default(),
        budget: Budget::default(),
        attention: Attention::default(),
        answer: Answer::default(),
        search: None,
    }
}

/// The router is wanted for any of the three flags — all 8 combinations.
#[test]
fn wants_chat_router_is_true_for_any_of_discord_telegram_or_web() {
    for discord in [false, true] {
        for telegram in [false, true] {
            for web in [false, true] {
                let config = config(web);
                assert_eq!(
                    wants_chat_router(discord, telegram, &config),
                    discord || telegram || web,
                    "discord={discord} telegram={telegram} web={web}"
                );
            }
        }
    }
}

/// With `[web]`, the router serves `app:owner` — a stored `Out` row — and refuses
/// `discord:1` (no Discord gateway registered).
#[tokio::test]
async fn a_router_with_app_serves_app_owner_and_refuses_discord() {
    let store = Arc::new(MemoryStore::new());
    let router = with_app_platform(
        ChatRouter::new(),
        &config(true),
        store.clone(),
        Arc::new(FakeClock::new()),
    );
    router
        .send(Outbound::text(ChannelRef::app("owner"), "a"))
        .await
        .unwrap();
    let rows = store.app_messages_recent("app:owner", 10).await.unwrap();
    assert_eq!(rows.len(), 1, "the app send stored a row");
    let err = router
        .send(Outbound::text(ChannelRef("discord:1".to_string()), "a"))
        .await
        .unwrap_err();
    assert!(matches!(err, ChatError::Refused(_)), "{err}");
}

/// Without `[web]`, `with_app_platform` registers nothing: `app:owner` is refused.
#[tokio::test]
async fn no_web_means_no_app_platform() {
    let store = Arc::new(MemoryStore::new());
    let router = with_app_platform(
        ChatRouter::new(),
        &config(false),
        store.clone(),
        Arc::new(FakeClock::new()),
    );
    let err = router
        .send(Outbound::text(ChannelRef::app("owner"), "a"))
        .await
        .unwrap_err();
    assert!(matches!(err, ChatError::Refused(_)), "{err}");
    assert!(
        store
            .app_messages_recent("app:owner", 10)
            .await
            .unwrap()
            .is_empty()
    );
}
