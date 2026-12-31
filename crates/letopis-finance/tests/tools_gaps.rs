//! The coverage gaps in the `totals` footer: accounts whose stored data ends before `to`,
//! accounts never synced and accounts whose first sync never finished are named; an account
//! that is synced and covers `to` is not.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, insert_account, insert_sync_state, insert_tx};
use letopis_finance::commands::Ctx;
use letopis_finance::store::Store;
use letopis_finance::tools::run_tool;
use letopis_finance::{Config, FixedClock};
use serde_json::{Map, Value, json};

const NOW: &str = "2026-12-20T10:00:00Z";

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

fn ctx_from(store: &Store) -> Ctx {
    Ctx {
        config: Config::from_map(common::test_config().as_object().expect("config"))
            .expect("config"),
        provider: Arc::new(FakeProvider::default()),
        store: store.clone(),
        clock: Arc::new(FixedClock::new(NOW.parse().expect("time"))),
        tz: jiff::tz::TimeZone::get("Europe/Sofia").expect("tz"),
        captures: None,
    }
}

async fn one_tx(store: &Store, id: &str, account: &str, date: &str) {
    insert_tx(
        store,
        id,
        account,
        "-1.00",
        "BGN",
        "booked",
        Some(date),
        None,
        None,
        Some("Shop"),
        "x",
        None,
    )
    .await;
}

#[tokio::test]
async fn the_footer_names_the_accounts_whose_data_does_not_reach_to() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    // Synced, but its data ends before `to`.
    insert_account(
        &store,
        "a1",
        Some("Main"),
        "Main account",
        None,
        "BGN",
        None,
        "active",
    )
    .await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-11-30"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    one_tx(&store, "t1", "a1", "2026-11-10").await;
    // Never synced: no `sync_state` row at all.
    insert_account(&store, "a2", None, "Savings", None, "BGN", None, "active").await;
    one_tx(&store, "t2", "a2", "2026-12-01").await;
    // Connected, but the first walk never finished.
    insert_account(&store, "a3", None, "Fresh", None, "BGN", None, "active").await;
    insert_sync_state(&store, "a3", None, false, None).await;
    one_tx(&store, "t3", "a3", "2026-12-02").await;
    // Synced and covering `to`: no gap.
    insert_account(&store, "a4", None, "Covered", None, "BGN", None, "active").await;
    insert_sync_state(
        &store,
        "a4",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    one_tx(&store, "t4", "a4", "2026-12-03").await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-11-01", "to": "2026-12-15"})),
    )
    .await
    .expect("totals");
    let gaps = text
        .lines()
        .find(|l| l.starts_with("gaps: "))
        .expect("the gaps line");
    assert_eq!(
        gaps,
        "gaps: Main has data only until 2026-11-30 · Savings never synced · \
         Fresh first sync not finished"
    );
    assert!(!gaps.contains("Covered"), "a covered account is not named");
    assert_eq!(
        text.lines().last(),
        Some(gaps),
        "the gaps line is the footer's last line"
    );
}

#[tokio::test]
async fn no_gaps_line_when_every_account_is_synced_and_covers_to() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(
        &store,
        "a1",
        Some("Main"),
        "Main account",
        None,
        "BGN",
        None,
        "active",
    )
    .await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    one_tx(&store, "t1", "a1", "2026-12-01").await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-11-01", "to": "2026-12-15"})),
    )
    .await
    .expect("totals");
    assert!(!text.contains("gaps: "), "{}", text);
}

/// One synced account (Main, covered through `2026-12-20`) and one never synced (Ghost).
async fn synced_and_never() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(
        &store,
        "a1",
        Some("Main"),
        "Main account",
        None,
        "BGN",
        None,
        "active",
    )
    .await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-12-20"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    one_tx(&store, "t1", "a1", "2026-12-01").await;
    insert_account(&store, "a2", None, "Ghost", None, "BGN", None, "active").await;
    let ctx = ctx_from(&store);
    (dir, ctx)
}

#[tokio::test]
async fn the_accounts_footer_names_the_never_synced_account() {
    let (_d, ctx) = synced_and_never().await;
    let text = run_tool(&ctx, "accounts", args(json!({})))
        .await
        .expect("accounts");
    assert_eq!(
        text.lines().last(),
        Some("gaps: Ghost never synced"),
        "{}",
        text
    );
}

#[tokio::test]
async fn the_balances_footer_names_the_never_synced_account() {
    let (_d, ctx) = synced_and_never().await;
    let text = run_tool(&ctx, "balances", args(json!({})))
        .await
        .expect("balances");
    assert_eq!(
        text.lines().last(),
        Some("gaps: Ghost never synced"),
        "{}",
        text
    );
}

#[tokio::test]
async fn the_transactions_footer_names_the_never_synced_account() {
    let (_d, ctx) = synced_and_never().await;
    let text = run_tool(&ctx, "transactions", args(json!({})))
        .await
        .expect("transactions");
    assert_eq!(
        text.lines().last(),
        Some("gaps: Ghost never synced"),
        "{}",
        text
    );
}
