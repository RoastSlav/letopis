//! [`Hub::build`] against the dev database: the config in, the whole hub out — with no
//! crypto-provider helper, because the hub installs the provider itself.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]
#![allow(
    clippy::print_stderr,
    reason = "the cleanup guard in Drop logs a failed drop to stderr; there is no logging subscriber in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::civil::Time;
use jiff::tz::TimeZone;
use letopis_config::{
    Answer, Attention, Budget, Config, Database, Discord, Dreaming, Embeddings, General, Pricing,
    Provider, ReasoningBudget, ReasoningStyle, Roles, Schedule, Secret, Speech, Vault,
};
use letopis_core::ports::JobQueue;
use letopis_hub::{Hub, NullChat};

mod common;
mod plugin_support;
use common::TestDatabase;

/// A minimal but complete config: one local OpenAI provider, every role on it, an
/// embeddings endpoint, the dev database from the environment.
fn config(data_dir: &std::path::Path, database_url: &str) -> Config {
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
            data_dir: data_dir.to_path_buf(),
        },
        database: Database {
            url: Secret::new(database_url),
        },
        channels: letopis_config::Channels::default(),
        telegram: None,
        discord: Discord {
            token: Secret::new("not-a-real-token"),
            owner_id: 1,
        },
        ntfy: None,
        api: None,
        web: None,
        plugins: letopis_config::Plugins::default(),
        collector: letopis_config::Collector::default(),
        vault: Vault {
            dir: data_dir.join("vault"),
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
        // The pricing defaults; this test is about the hub building, not pricing.
        pricing: Pricing::default(),
        // The budget defaults (soft mode); the guard builds over them.
        budget: Budget::default(),
        attention: Attention::default(),
        answer: Answer::default(),
        search: None,
    }
}

/// The hub builds from a real config with no crypto-provider helper: the ring provider
/// is installed inside `Hub::build`. Skipped when
/// `LETOPIS_TEST_DATABASE_URL` is not set, like the store tests.
#[tokio::test]
async fn hub_builds_from_a_config_without_a_crypto_helper() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    // The database drops when `database` drops, after everything built over it.
    let database = TestDatabase::create(&server_url).await;
    let database_url = database.url();
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::build(config(dir.path(), &database_url), Arc::new(NullChat))
        .await
        .expect("the hub builds from the config");
    // The embedder came from the config, the file store is under the data dir.
    assert!(hub.deps.embedder.is_some(), "the embedder is configured");
    // Building twice is fine: installing the provider again is harmless.
    let again = Hub::build(config(dir.path(), &database_url), Arc::new(NullChat))
        .await
        .expect("the hub builds twice");
    assert!(again.deps.embedder.is_some());
}

/// The hub built with a [`SimClock`] reports that clock through `deps.clock`, and
/// moving the clock moves `deps.clock.now()` — the simulation's handle on time.
/// Skipped when `LETOPIS_TEST_DATABASE_URL` is not set, like the other hub-build tests.
#[tokio::test]
async fn a_hub_built_with_a_sim_clock_reports_that_clock() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    // The database drops when `database` drops, after everything built over it.
    let database = TestDatabase::create(&server_url).await;
    let database_url = database.url();
    let dir = tempfile::tempdir().unwrap();
    let tz = TimeZone::get("Europe/Sofia").unwrap();
    let clock = Arc::new(letopis_hub::SimClock::at(
        tz.clone(),
        letopis_testkit::fixtures::ts("2026-12-13T06:05:00Z"),
    ));
    let hub = letopis_hub::Hub::build_with(
        config(dir.path(), &database_url),
        Arc::new(NullChat),
        clock.clone(),
    )
    .await
    .expect("the hub builds over the sim clock");
    assert_eq!(
        hub.deps.clock.now(),
        letopis_testkit::fixtures::ts("2026-12-13T06:05:00Z"),
        "the hub reports the time the sim clock holds"
    );
    assert_eq!(hub.deps.clock.time_zone().iana_name(), Some("Europe/Sofia"));
    // Moving the clock moves what every service reads through the port.
    clock.set(letopis_testkit::fixtures::ts("2026-12-14T18:00:00Z"));
    assert_eq!(
        hub.deps.clock.now(),
        letopis_testkit::fixtures::ts("2026-12-14T18:00:00Z"),
        "moving the sim clock moves deps.clock.now()"
    );
}

/// A read-only build (`letopis preview`) queues no startup price refresh; the normal
/// build over the same empty database does. Skipped when `LETOPIS_TEST_DATABASE_URL` is
/// not set, like the other hub-build tests.
#[tokio::test]
async fn a_read_only_build_queues_no_startup_refresh() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    let tz = TimeZone::get("Europe/Sofia").unwrap();
    let at = letopis_testkit::fixtures::ts("2026-12-18T17:00:00Z");
    let far = letopis_testkit::fixtures::ts("2030-01-01T00:00:00Z");
    let dir = tempfile::tempdir().unwrap();
    // Read-only: no job on a fresh database.
    let quiet = TestDatabase::create(&server_url).await;
    let hub = Hub::build_read_only(
        config(dir.path(), &quiet.url()),
        Arc::new(NullChat),
        Arc::new(letopis_hub::SimClock::at(tz.clone(), at)),
        |deps| deps,
    )
    .await
    .unwrap();
    assert!(hub.store.due_counts(far).await.unwrap().is_empty());
    // The normal build queues the refresh (the stored table is missing).
    let busy = TestDatabase::create(&server_url).await;
    let hub = Hub::build_with(
        config(dir.path(), &busy.url()),
        Arc::new(NullChat),
        Arc::new(letopis_hub::SimClock::at(tz, at)),
    )
    .await
    .unwrap();
    assert!(!hub.store.due_counts(far).await.unwrap().is_empty());
}

/// The hub's install delegates to `letopis_llm::ring_provider` — after it
/// the process has a default rustls crypto provider, and calling it again is harmless.
#[test]
fn install_tls_provider_leaves_a_default_crypto_provider() {
    letopis_hub::install_tls_provider();
    letopis_hub::install_tls_provider();
    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
}

/// The dream the hub builds carries the same-person module — composed
/// after the pages module, so the nightly run proposes same-person merges. Skipped when
/// `LETOPIS_TEST_DATABASE_URL` is not set, like the other hub-build tests.
#[tokio::test]
async fn the_built_dream_carries_the_same_person_module() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    // The database drops when `database` drops, after everything built over it.
    let database = TestDatabase::create(&server_url).await;
    let database_url = database.url();
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::build(config(dir.path(), &database_url), Arc::new(NullChat))
        .await
        .expect("the hub builds from the config");
    let names = hub.dream.module_names();
    let pages = names
        .iter()
        .position(|name| *name == "pages")
        .expect("the pages module is composed");
    let same_person = names.iter().position(|name| *name == "same_person");
    assert!(
        same_person.is_some(),
        "the same-person module is wired into the hub's dream: {names:?}"
    );
    assert!(
        same_person.unwrap() > pages,
        "the same-person module comes after the pages module: {names:?}"
    );
}

/// An approved plugin's declared tools reach Bayun, and the hub's registry is the one the
/// supervisors will use. The first build only prepares the database for the approval.
#[tokio::test]
async fn the_built_bayun_carries_the_approved_plugins_tools() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let plugins = tempfile::tempdir().unwrap();
    plugin_support::plant_echo(plugins.path(), str::to_string);
    let mut cfg = config(dir.path(), &database.url());
    cfg.plugins = plugin_support::echo_config(plugins.path());
    let first = Hub::build(cfg.clone(), Arc::new(NullChat)).await.unwrap();
    assert!(
        !first.bayun.tool_lines().contains("echo_say"),
        "not approved yet"
    );
    letopis_hub::plugins::approve_plugin(
        &*first.deps.store,
        plugins.path(),
        "echo",
        "2026-12-19T10:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    let hub = Hub::build(cfg, Arc::new(NullChat)).await.unwrap();
    assert!(
        hub.bayun
            .tool_lines()
            .contains("echo_say(text: What to echo): Echoes its arguments. (from the echo plugin)")
    );
    assert!(hub.plugins.manifest("echo").is_some());
}
