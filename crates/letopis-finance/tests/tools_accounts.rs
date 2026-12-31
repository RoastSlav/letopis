//! The `accounts` and `balances` tools over fixture data: masked IBANs only, the latest
//! balance per account and currency, the data-as-of from `sync_state`, archived accounts
//! marked and shown only when named.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, insert_account, insert_balance, insert_sync_state, insert_tx};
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

/// Main (active, BGN) and Savings (archived, EUR), balances and one stored transaction each.
async fn rig() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(
        &store,
        "a1",
        Some("Main"),
        "Main account",
        Some("BG80 **** 1234"),
        "BGN",
        Some("PERSONAL"),
        "active",
    )
    .await;
    insert_account(&store, "a2", None, "Savings", None, "EUR", None, "archived").await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "-12.30",
        "BGN",
        "booked",
        Some("2026-11-01"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a2",
        "-9.99",
        "EUR",
        "booked",
        Some("2026-12-05"),
        None,
        None,
        Some("Landlord"),
        "rent",
        None,
    )
    .await;
    // Two booked: the later reference date wins.
    insert_balance(
        &store,
        "b1",
        "a1",
        "booked",
        "100.50",
        "BGN",
        Some("2026-12-18"),
        "2026-12-18T10:00:00Z",
    )
    .await;
    insert_balance(
        &store,
        "b2",
        "a1",
        "booked",
        "90.00",
        "BGN",
        Some("2026-12-19"),
        "2026-12-19T10:00:00Z",
    )
    .await;
    // Two available on the same reference date: the later fetch wins.
    insert_balance(
        &store,
        "b3",
        "a1",
        "available",
        "80.00",
        "BGN",
        Some("2026-12-18"),
        "2026-12-19T08:00:00Z",
    )
    .await;
    insert_balance(
        &store,
        "b4",
        "a1",
        "available",
        "75.00",
        "BGN",
        Some("2026-12-18"),
        "2026-12-19T09:00:00Z",
    )
    .await;
    insert_balance(
        &store,
        "b5",
        "a1",
        "booked",
        "10.00",
        "EUR",
        Some("2026-12-17"),
        "2026-12-17T10:00:00Z",
    )
    .await;
    insert_balance(
        &store,
        "b6",
        "a2",
        "booked",
        "500.00",
        "EUR",
        Some("2026-12-16"),
        "2026-12-16T10:00:00Z",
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
    let ctx = ctx_from(&store);
    (dir, ctx)
}

#[tokio::test]
async fn the_accounts_tool_lists_every_account_masked_and_with_its_last_balance() {
    let (_d, ctx) = rig().await;
    let text = run_tool(&ctx, "accounts", args(json!({})))
        .await
        .expect("accounts");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "two accounts, the footer and the gaps line");
    assert!(
        lines[0].starts_with("1. Main · BG80 **** 1234 · BGN · PERSONAL · active · last balance: booked 90.00 BGN (2026-12-19) · data as of: 2026-12-20T10:00:00Z"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].starts_with("2. Savings · — · EUR · — · archived · last balance: booked 500.00 EUR (2026-12-16) · data as of: never synced"),
        "{}",
        lines[1]
    );
    assert!(!text.contains("BG80BGBB"), "only the masked IBAN is shown");
    assert_eq!(
        lines[2],
        "accounts: Main, Savings · range: 2026-11-01–2026-12-05 · pending: excluded · \
         currencies: BGN, EUR (not converted) · data as of 2026-12-20T10:00:00Z"
    );
    assert_eq!(lines[3], "gaps: Savings never synced");
}

#[tokio::test]
async fn balances_show_the_latest_per_account_and_currency_and_hide_archived_ones() {
    let (_d, ctx) = rig().await;
    let text = run_tool(&ctx, "balances", args(json!({})))
        .await
        .expect("balances");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "Main · BGN · booked 90.00 BGN (2026-12-19) · available 75.00 BGN (2026-12-18)"
    );
    assert_eq!(lines[1], "Main · EUR · booked 10.00 EUR (2026-12-17)");
    assert!(
        !text.contains("Savings"),
        "archived accounts are not included by default"
    );
    assert_eq!(
        lines[2],
        "accounts: Main · range: 2026-11-01–2026-11-01 · pending: excluded · \
         currencies: BGN, EUR (not converted) · data as of 2026-12-20T10:00:00Z"
    );
}

#[tokio::test]
async fn a_named_archived_account_shows_its_balances() {
    let (_d, ctx) = rig().await;
    let text = run_tool(&ctx, "balances", args(json!({"account": "Savings"})))
        .await
        .expect("balances");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Savings · EUR · booked 500.00 EUR (2026-12-16)");
    assert_eq!(
        lines[1],
        "accounts: Savings · range: 2026-12-05–2026-12-05 · pending: excluded · \
         currencies: EUR (not converted) · data as of never synced"
    );
}

#[tokio::test]
async fn an_unknown_tool_and_unknown_arguments_are_errors() {
    let (_d, ctx) = rig().await;
    // A name that is no tool.
    let e = run_tool(&ctx, "bogus", args(json!({})))
        .await
        .expect_err("unknown tool");
    assert!(e.message.contains("bogus"), "{}", e.message);
    let e = run_tool(&ctx, "balances", args(json!({"nope": 1})))
        .await
        .expect_err("unknown argument");
    assert!(e.message.contains("nope"), "{}", e.message);
}

#[tokio::test]
async fn the_accounts_rows_are_numbered_like_the_owner_list_and_the_numbers_name_accounts() {
    let (_d, ctx) = rig().await;
    let text = run_tool(&ctx, "accounts", args(json!({})))
        .await
        .expect("accounts");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("1. Main ·"), "{}", lines[0]);
    assert!(lines[1].starts_with("2. Savings ·"), "{}", lines[1]);
    // The number the accounts tool prints is the one transactions accepts.
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"account": "2", "from": "2026-11-01", "to": "2026-12-31"})),
    )
    .await
    .expect("transactions");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "one row, the footer and the gaps line");
    assert!(lines[0].contains("Landlord"), "{}", lines[0]);
    assert!(
        !text.contains("Shop"),
        "the first account's rows are not shown"
    );
    assert!(lines[1].starts_with("accounts: Savings ·"), "{}", lines[1]);
    assert_eq!(lines[2], "gaps: Savings never synced");
}

#[tokio::test]
async fn unreadable_balance_amounts_are_counted_not_silent() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_balance(
        &store,
        "b1",
        "a1",
        "booked",
        "not a number",
        "BGN",
        Some("2026-12-19"),
        "2026-12-19T10:00:00Z",
    )
    .await;
    insert_balance(
        &store,
        "b2",
        "a1",
        "available",
        "5.00",
        "BGN",
        Some("2026-12-18"),
        "2026-12-18T10:00:00Z",
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(&ctx, "accounts", args(json!({})))
        .await
        .expect("accounts");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "the account, the count, the footer and the gaps line"
    );
    assert!(lines[0].contains("last balance: none"), "{}", lines[0]);
    assert_eq!(lines[1], "1 row not shown (unreadable amount)");
    let text = run_tool(&ctx, "balances", args(json!({})))
        .await
        .expect("balances");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "the balance, the count, the footer and the gaps line"
    );
    assert_eq!(lines[0], "Main · BGN · available 5.00 BGN (2026-12-18)");
    assert_eq!(lines[1], "1 row not shown (unreadable amount)");
}

#[tokio::test]
async fn bank_account_text_is_cleaned_and_cut_wherever_a_tool_prints_it() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    let noisy = format!("Bank\n{}", "x".repeat(200));
    insert_account(
        &store,
        "a1",
        None,
        &noisy,
        None,
        "BGN",
        Some("PERSONAL\naccount"),
        "active",
    )
    .await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "-1.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let expected = format!("Bank {}", "x".repeat(75));
    assert_eq!(expected.chars().count(), 80);

    let text = run_tool(&ctx, "accounts", args(json!({})))
        .await
        .expect("accounts");
    let row = text.lines().next().expect("row");
    assert!(row.starts_with(&format!("1. {expected}")), "{}", row);
    assert!(row.contains("PERSONAL account"), "{}", row);
    let accounts_footer = text
        .lines()
        .find(|l| l.starts_with("accounts: "))
        .expect("footer");
    assert!(
        accounts_footer.contains(&expected),
        "the footer labels are cleaned too"
    );

    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("transactions");
    let footer = text
        .lines()
        .find(|l| l.starts_with("accounts: "))
        .expect("footer");
    let first = footer.split(" · ").next().expect("accounts field");
    assert_eq!(first, format!("accounts: {expected}"));
}
