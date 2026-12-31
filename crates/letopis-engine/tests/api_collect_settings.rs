//! `GET /v1/collect/settings`: the stored `[collector.<client>]` section the
//! collector reads from the hub — read live from the store, the calling client's own
//! section only, members that are not objects dropped.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::ports::{Clock, SettingsRepo};
use letopis_engine::api_collect_settings::settings_for;
use serde_json::{Value, json};

/// Seeds the stored `collector` section.
async fn seed(tb: &Testbed, value: Value) {
    tb.store
        .set_section("collector", Some(value), "test", tb.clock.now())
        .await
        .unwrap();
}

/// 1. No stored section: nothing to serve.
#[tokio::test]
async fn no_section_is_none() {
    let tb = Testbed::new();
    assert!(settings_for(&tb.deps(), "laptop").await.unwrap().is_none());
}

/// 2. The client's section comes back with both members, as stored.
#[tokio::test]
async fn a_clients_section_is_returned_with_its_members() {
    let tb = Testbed::new();
    seed(
        &tb,
        json!({"laptop": {"firefox": {"keep_query": true}, "folders": {"enabled": true}}}),
    )
    .await;
    let answer = settings_for(&tb.deps(), "laptop").await.unwrap();
    assert_eq!(
        answer,
        Some(json!({"firefox": {"keep_query": true}, "folders": {"enabled": true}}))
    );
}

/// 3. Other clients' sections are not returned: only the caller's own.
#[tokio::test]
async fn other_clients_sections_are_not_returned() {
    let tb = Testbed::new();
    seed(
        &tb,
        json!({"desktop": {"firefox": {"keep_query": true}}, "laptop": {"firefox": {"keep_query": false}}}),
    )
    .await;
    let answer = settings_for(&tb.deps(), "laptop").await.unwrap();
    assert_eq!(answer, Some(json!({"firefox": {"keep_query": false}})));
}

/// 4. A member that is not an object is dropped; the rest still serves.
#[tokio::test]
async fn a_member_that_is_not_an_object_is_dropped() {
    let tb = Testbed::new();
    seed(
        &tb,
        json!({"laptop": {"firefox": "yes", "folders": {"enabled": true}}}),
    )
    .await;
    let answer = settings_for(&tb.deps(), "laptop").await.unwrap();
    assert_eq!(answer, Some(json!({"folders": {"enabled": true}})));
}

/// 5. A client section with no object members: nothing to serve.
#[tokio::test]
async fn an_empty_client_section_is_none() {
    let tb = Testbed::new();
    seed(&tb, json!({"laptop": {}})).await;
    assert!(settings_for(&tb.deps(), "laptop").await.unwrap().is_none());
}

/// 5b. An empty member is not served: a client with only empty members has nothing, and
///     one empty and one filled member serves only the filled one.
#[tokio::test]
async fn an_empty_member_is_not_served() {
    let tb = Testbed::new();
    seed(&tb, json!({"laptop": {"firefox": {}}})).await;
    assert!(settings_for(&tb.deps(), "laptop").await.unwrap().is_none());
    seed(
        &tb,
        json!({"laptop": {"firefox": {}, "folders": {"enabled": true}}}),
    )
    .await;
    let answer = settings_for(&tb.deps(), "laptop").await.unwrap();
    assert_eq!(answer, Some(json!({"folders": {"enabled": true}})));
}
