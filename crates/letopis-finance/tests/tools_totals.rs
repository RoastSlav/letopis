//! The `totals` tool: money in, out and net per currency over booked rows of the spending
//! accounts, grouped by counterparty, month or not; the defaults and the caps.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, insert_account, insert_sync_state, insert_tx, insert_tx_transfer};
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

/// An active account whose `include_spending` flag is set as given.
async fn spending_account(store: &Store, id: &str, name: &str, currency: &str, spending: bool) {
    sqlx::query(
        "INSERT INTO accounts (id, identity, label, name, iban_masked, currency, kind, \
         include_spending, status, created_at) \
         VALUES (?, ?, NULL, ?, NULL, ?, NULL, ?, 'active', '2026-12-01T00:00:00Z')",
    )
    .bind(id)
    .bind(id)
    .bind(name)
    .bind(currency)
    .bind(i64::from(spending))
    .execute(store.pool())
    .await
    .expect("insert account");
}

/// Main (BGN), Spent (BGN, not for spending) and Euro (EUR), all synced; booked rows in
/// and out for December, a pending, a superseded, an `other` and an unreadable row, one
/// November row, and a secret row on the account that does not count for spending.
async fn rig() -> (tempfile::TempDir, Ctx) {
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
    spending_account(&store, "a2", "Spent", "BGN", false).await;
    spending_account(&store, "a3", "Euro", "EUR", true).await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "250.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Employer"),
        "salary",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "-12.30",
        "BGN",
        "booked",
        Some("2026-12-01"),
        None,
        None,
        Some("Shop"),
        "coffee",
        Some("t2b"),
    )
    .await;
    insert_tx(
        &store,
        "t2b",
        "a1",
        "-13.30",
        "BGN",
        "booked",
        Some("2026-12-02"),
        None,
        None,
        Some("Shop"),
        "coffee corrected",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t3",
        "a1",
        "-100.00",
        "BGN",
        "booked",
        Some("2026-12-05"),
        None,
        None,
        Some("Landlord"),
        "rent",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t4",
        "a1",
        "-5.00",
        "BGN",
        "pending",
        None,
        None,
        Some("2026-12-15"),
        Some("Cafe"),
        "tea",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t7",
        "a1",
        "-3.00",
        "BGN",
        "other",
        Some("2026-12-08"),
        None,
        None,
        Some("Ghost"),
        "gone",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t8",
        "a1",
        "-999.00",
        "BGN",
        "booked",
        Some("2026-11-15"),
        None,
        None,
        Some("Old"),
        "out of range",
        None,
    )
    .await;
    insert_tx(
        &store,
        "tbad",
        "a1",
        "not a number",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("Shop"),
        "unreadable",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t9",
        "a3",
        "-9.99",
        "EUR",
        "booked",
        Some("2026-12-06"),
        None,
        None,
        Some("Landlord"),
        "rent",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t10",
        "a2",
        "-50.00",
        "BGN",
        "booked",
        Some("2026-12-04"),
        None,
        None,
        Some("Secret"),
        "spend",
        None,
    )
    .await;
    for account in ["a1", "a3"] {
        insert_sync_state(
            &store,
            account,
            Some("2026-12-19"),
            true,
            Some("2026-12-20T10:00:00Z"),
        )
        .await;
    }
    let ctx = ctx_from(&store);
    (dir, ctx)
}

#[tokio::test]
async fn the_month_totals_match_hand_computed_decimals_and_hide_what_listings_hide() {
    let (_d, ctx) = rig().await;
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-11-01", "to": "2026-12-15"})),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "2026-12 · in 250.00 BGN · out 113.30 BGN · net 136.70 BGN"
    );
    assert_eq!(
        lines[1],
        "2026-12 · in 0.00 EUR · out 9.99 EUR · net -9.99 EUR"
    );
    assert_eq!(
        lines[2],
        "2026-11 · in 0.00 BGN · out 999.00 BGN · net -999.00 BGN"
    );
    assert_eq!(lines[3], "1 row not shown (unreadable amount)");
    assert_eq!(
        lines[4],
        "accounts: Main, Euro · range: 2026-11-15–2026-12-10 · pending: excluded · \
         currencies: BGN, EUR (not converted) · data as of 2026-12-20T10:00:00Z"
    );
    assert_eq!(
        lines.len(),
        5,
        "three month rows, the notice and the footer"
    );
    assert!(
        !text.contains("Spent"),
        "an account not for spending is left out"
    );
    assert!(!text.contains("163.30"), "its rows are not summed: {text}");
    assert!(!text.contains("12.30"), "the superseded row is not summed");
    assert!(!text.contains("Ghost"), "other rows are not summed");
}

#[tokio::test]
async fn totals_leave_out_own_transfers_and_the_footer_counts_them() {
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
    insert_tx(
        &store,
        "t1",
        "a1",
        "250.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Employer"),
        "salary",
        None,
    )
    .await;
    insert_tx_transfer(
        &store,
        "t2",
        "a1",
        "70.00",
        "BGN",
        "2026-12-05",
        "Own savings",
    )
    .await;
    insert_tx_transfer(
        &store,
        "t3",
        "a1",
        "-70.00",
        "BGN",
        "2026-12-06",
        "Own main",
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-11-01", "to": "2026-12-15"})),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "2026-12 · in 250.00 BGN · out 0.00 BGN · net 250.00 BGN"
    );
    assert!(lines[1].contains(" · own transfers excluded (2)"), "{text}");
    assert!(
        !text.contains("70.00"),
        "the transfer rows are not summed: {text}"
    );
}

#[tokio::test]
async fn the_counterparty_grouping_shows_the_top_groups_by_absolute_sum() {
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
    let rows = [
        ("Employer", "250.00", "2026-12-10"),
        ("Landlord", "-100.00", "2026-12-05"),
        ("Shop", "-12.30", "2026-12-01"),
        ("Cafe", "-7.00", "2026-12-03"),
        ("Now", "-1.50", "2026-12-12"),
    ];
    for (i, (party, amount, date)) in rows.iter().enumerate() {
        insert_tx(
            &store,
            &format!("t{i}"),
            "a1",
            amount,
            "BGN",
            "booked",
            Some(date),
            None,
            None,
            Some(party),
            "x",
            None,
        )
        .await;
    }
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-11-01", "to": "2026-12-15", "by": "counterparty", "top": 3})),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "Employer · in 250.00 BGN · out 0.00 BGN · net 250.00 BGN"
    );
    assert_eq!(
        lines[1],
        "Landlord · in 0.00 BGN · out 100.00 BGN · net -100.00 BGN"
    );
    assert_eq!(
        lines[2],
        "Shop · in 0.00 BGN · out 12.30 BGN · net -12.30 BGN"
    );
    assert_eq!(lines.len(), 4, "three rows and the footer");
    assert!(!text.contains("Cafe"), "the smaller groups are cut");
}

#[tokio::test]
async fn the_top_defaults_to_ten_and_caps_at_twenty() {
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
    for i in 0..25 {
        insert_tx(
            &store,
            &format!("t{i}"),
            "a1",
            "-1.00",
            "BGN",
            "booked",
            Some("2026-12-10"),
            None,
            None,
            Some(&format!("P{i:02}")),
            "x",
            None,
        )
        .await;
    }
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "by": "counterparty"})),
    )
    .await
    .expect("totals");
    assert_eq!(text.lines().count(), 11, "the default top is 10");
    assert_eq!(
        text.lines().next().expect("first"),
        "P00 · in 0.00 BGN · out 1.00 BGN · net -1.00 BGN"
    );
    assert!(!text.contains("P10 ·"), "the eleventh group is cut");
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "by": "counterparty", "top": 50})),
    )
    .await
    .expect("totals");
    assert_eq!(text.lines().count(), 21, "top is capped at 20");
    assert!(text.lines().nth(19).expect("twentieth").starts_with("P19"));
    assert!(!text.contains("P20 ·"), "the twenty-first group is cut");
}

#[tokio::test]
async fn the_month_grouping_keeps_at_most_thirty_six_months_per_currency() {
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
    let mut n = 0;
    for year in 2023..=2026 {
        for month in 1..=12 {
            if year == 2023 && month < 12 {
                continue;
            }
            insert_tx(
                &store,
                &format!("t{n}"),
                "a1",
                "-1.00",
                "BGN",
                "booked",
                Some(&format!("{year}-{month:02}-15")),
                None,
                None,
                Some("Shop"),
                "x",
                None,
            )
            .await;
            n += 1;
        }
    }
    assert_eq!(n, 37, "thirty-seven months in the range");
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2023-12-20", "to": "2026-12-20"})),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 37, "thirty-six month rows and the footer");
    assert_eq!(
        lines[0],
        "2026-12 · in 0.00 BGN · out 1.00 BGN · net -1.00 BGN"
    );
    assert_eq!(
        lines[35],
        "2024-01 · in 0.00 BGN · out 1.00 BGN · net -1.00 BGN"
    );
    assert!(!text.contains("2023-12 ·"), "the oldest month is dropped");
    assert!(
        lines[36].starts_with("accounts: Main · range: 2023-12-15–2026-12-15"),
        "the footer still says what the data covers"
    );
}

#[tokio::test]
async fn by_none_shows_one_row_per_currency_and_a_named_account_counts() {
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
    spending_account(&store, "a2", "Spent", "BGN", false).await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "250.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Employer"),
        "salary",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "-12.30",
        "BGN",
        "booked",
        Some("2026-12-01"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t3",
        "a2",
        "-50.00",
        "BGN",
        "booked",
        Some("2026-12-04"),
        None,
        None,
        Some("Secret"),
        "spend",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "by": "none"})),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "in 250.00 BGN · out 12.30 BGN · net 237.70 BGN");
    assert_eq!(lines.len(), 2, "one row and the footer");
    // A named account counts even when it does not count for spending by default.
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "account": "Spent"})),
    )
    .await
    .expect("totals");
    assert_eq!(
        text.lines().next().expect("row"),
        "2026-12 · in 0.00 BGN · out 50.00 BGN · net -50.00 BGN"
    );
}

#[tokio::test]
async fn a_bad_by_or_top_is_a_tool_error() {
    let (_d, ctx) = rig().await;
    let e = run_tool(&ctx, "totals", args(json!({"by": "week"})))
        .await
        .expect_err("bad by");
    assert!(e.message.contains("`by`"), "{}", e.message);
    let e = run_tool(&ctx, "totals", args(json!({"top": 0})))
        .await
        .expect_err("top below one");
    assert!(e.message.contains("at least 1"), "{}", e.message);
    let e = run_tool(&ctx, "totals", args(json!({"top": "abc"})))
        .await
        .expect_err("top not a number");
    assert!(e.message.contains("not a number"), "{}", e.message);
}

#[tokio::test]
async fn the_counterparty_label_is_cleaned_and_cut_like_bank_text() {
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
    // A counterparty with a newline, a format character, Cyrillic text and 200 characters.
    let noisy = format!("Тест\n\u{200B}{}", "п".repeat(200));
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
        Some(&noisy),
        "x",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "by": "counterparty"})),
    )
    .await
    .expect("totals");
    let label = text
        .lines()
        .next()
        .expect("row")
        .split(" · ")
        .next()
        .expect("label");
    // The newline and the format character became one space; the text is cut to 80 chars.
    assert_eq!(label, format!("Тест {}", "п".repeat(75)));
    assert_eq!(label.chars().count(), 80, "cut to 80 characters");
    assert!(
        !label.contains('\n') && !label.contains('\u{200B}'),
        "the newline and the format character are gone"
    );
}

#[tokio::test]
async fn the_totals_range_and_currencies_ignore_pending_rows() {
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
    insert_tx(
        &store,
        "t1",
        "a1",
        "-1.00",
        "BGN",
        "booked",
        Some("2026-12-01"),
        None,
        None,
        Some("Shop"),
        "x",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "2.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Employer"),
        "y",
        None,
    )
    .await;
    // A pending row outside the booked range: its date and currency stay out of the footer.
    insert_tx(
        &store,
        "t3",
        "a1",
        "-9.99",
        "EUR",
        "pending",
        None,
        None,
        Some("2026-10-01"),
        Some("Cafe"),
        "z",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("totals");
    let footer = text
        .lines()
        .find(|l| l.starts_with("accounts: "))
        .expect("footer");
    assert_eq!(
        footer,
        "accounts: Main · range: 2026-12-01–2026-12-10 · pending: excluded · \
         currencies: BGN (not converted) · data as of 2026-12-20T10:00:00Z"
    );
    assert!(
        !text.contains("2026-10-01") && !text.contains("EUR"),
        "{}",
        text
    );
}

#[tokio::test]
async fn the_top_is_taken_per_currency_not_across_currencies() {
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
    insert_account(&store, "a2", None, "Euro", None, "EUR", None, "active").await;
    insert_sync_state(
        &store,
        "a1",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    insert_sync_state(
        &store,
        "a2",
        Some("2026-12-19"),
        true,
        Some("2026-12-20T10:00:00Z"),
    )
    .await;
    insert_tx(
        &store,
        "t1",
        "a1",
        "-100.00",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Big"),
        "x",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "-5.00",
        "BGN",
        "booked",
        Some("2026-12-05"),
        None,
        None,
        Some("Small"),
        "x",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t3",
        "a2",
        "-9.99",
        "EUR",
        "booked",
        Some("2026-12-06"),
        None,
        None,
        Some("EuroBig"),
        "x",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "totals",
        args(json!({
            "from": "2026-12-01",
            "to": "2026-12-15",
            "by": "counterparty",
            "top": 1
        })),
    )
    .await
    .expect("totals");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "Big · in 0.00 BGN · out 100.00 BGN · net -100.00 BGN"
    );
    assert_eq!(
        lines[1],
        "EuroBig · in 0.00 EUR · out 9.99 EUR · net -9.99 EUR"
    );
    assert_eq!(lines.len(), 3, "two rows and the footer");
    assert!(
        !text.contains("Small"),
        "the smaller BGN group is cut, not the EUR one"
    );
}
