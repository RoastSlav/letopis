//! The `transactions` tool over fixture data: range and account filters, the text filter,
//! the limit cap, superseded and `other` rows hidden, pending marked, and untrusted
//! counterparty text cleaned and cut.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{
    FakeProvider, insert_account, insert_sync_state, insert_tx, insert_tx_null_description,
    insert_tx_transfer,
};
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

/// One account, eleven rows: in range, out of range, superseded, `other`, pending, and two
/// with untrusted counterparty text (a newline and 200 characters; multi-byte characters).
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
    insert_tx(
        &store,
        "t1",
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
        "t2",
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
        "t3",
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
    // Superseded, so hidden.
    insert_tx(
        &store,
        "t5",
        "a1",
        "-7.00",
        "BGN",
        "booked",
        Some("2026-12-03"),
        None,
        None,
        Some("Shop"),
        "coffee",
        Some("t6"),
    )
    .await;
    insert_tx(
        &store,
        "t6",
        "a1",
        "-7.00",
        "BGN",
        "booked",
        Some("2026-12-03"),
        None,
        None,
        Some("Shop"),
        "coffee corrected",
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
        Some("2026-12-02"),
        None,
        None,
        Some("Ghost"),
        "gone",
        None,
    )
    .await;
    let noisy = format!("Shop\n{}", "x".repeat(200));
    insert_tx(
        &store,
        "t8",
        "a1",
        "-1.50",
        "BGN",
        "booked",
        Some("2026-12-12"),
        None,
        None,
        Some(&noisy),
        "long",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t9",
        "a1",
        "-2.00",
        "BGN",
        "booked",
        Some("2026-12-11"),
        None,
        None,
        Some("ą".repeat(100).as_str()),
        "wide",
        None,
    )
    .await;
    insert_tx(
        &store,
        "t10",
        "a1",
        "-1.50",
        "BGN",
        "booked",
        Some("2026-12-20"),
        None,
        None,
        Some("Now"),
        "today",
        None,
    )
    .await;
    // Outside the default range (the last 30 days from 2026-12-20).
    insert_tx(
        &store,
        "t11",
        "a1",
        "-999.00",
        "BGN",
        "booked",
        Some("2026-11-01"),
        None,
        None,
        Some("Old"),
        "out of range",
        None,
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

async fn call(ctx: &Ctx, extra: Value) -> String {
    let mut map = args(json!({"from": "2026-12-01", "to": "2026-12-15"}));
    match extra {
        Value::Object(obj) => map.extend(obj),
        _ => panic!("args must be an object"),
    }
    run_tool(ctx, "transactions", map)
        .await
        .expect("transactions")
}

#[tokio::test]
async fn the_range_is_inclusive_and_newest_first_with_superseded_and_other_rows_hidden() {
    let (_d, ctx) = rig().await;
    let text = call(&ctx, json!({})).await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8, "seven rows and the footer");
    assert_eq!(lines[0], "2026-12-15 · -5.00 BGN · Cafe · tea (pending)");
    assert_eq!(lines[6], "2026-12-01 · -12.30 BGN · Shop · coffee");
    assert!(!text.contains("Ghost"), "other rows are excluded");
    assert!(
        text.lines().filter(|l| l.ends_with("· coffee")).count() == 1,
        "the superseded row stays hidden"
    );
}

#[tokio::test]
async fn the_text_filter_matches_counterparty_and_description_case_insensitively() {
    let (_d, ctx) = rig().await;
    let text = call(&ctx, json!({"text": "SHOP"})).await;
    let lines: Vec<&str> = text.lines().collect();
    // The noisy counterparty starts with "Shop", so it matches too.
    assert_eq!(lines.len(), 4, "three rows and the footer");
    assert!(lines[0].starts_with("2026-12-12"), "{}", lines[0]);
    assert_eq!(lines[1], "2026-12-03 · -7.00 BGN · Shop · coffee corrected");
    assert_eq!(lines[2], "2026-12-01 · -12.30 BGN · Shop · coffee");
    let text = call(&ctx, json!({"text": "tea"})).await;
    assert_eq!(text.lines().count(), 2);
    assert!(text.lines().next() == Some("2026-12-15 · -5.00 BGN · Cafe · tea (pending)"));
}

#[tokio::test]
async fn the_amount_filters_compare_the_absolute_amount() {
    let (_d, ctx) = rig().await;
    let text = call(&ctx, json!({"min_amount": "100"})).await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "two rows and the footer");
    assert_eq!(lines[0], "2026-12-10 · 250.00 BGN · Employer · salary");
    assert_eq!(lines[1], "2026-12-05 · -100.00 BGN · Landlord · rent");
    let text = call(&ctx, json!({"max_amount": "12.30"})).await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "five rows and the footer");
    assert_eq!(lines[0], "2026-12-15 · -5.00 BGN · Cafe · tea (pending)");
    assert_eq!(lines[4], "2026-12-01 · -12.30 BGN · Shop · coffee");
}

#[tokio::test]
async fn the_limit_defaults_to_twenty_and_caps_at_fifty() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    for i in 0..60 {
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
            Some("P"),
            &format!("r{i}"),
            None,
        )
        .await;
    }
    let ctx = ctx_from(&store);
    let text = run_tool(&ctx, "transactions", args(json!({"limit": 100})))
        .await
        .expect("transactions");
    assert_eq!(
        text.lines().count(),
        52,
        "at most 50 rows, footer and gaps line kept"
    );
    let text = run_tool(&ctx, "transactions", args(json!({})))
        .await
        .expect("transactions");
    assert_eq!(text.lines().count(), 22, "the default limit is 20");
    assert!(
        text.lines()
            .next()
            .expect("first line")
            .starts_with("2026-12-10")
    );
}

#[tokio::test]
async fn untrusted_counterparty_text_is_cleaned_and_cut_to_eighty_characters() {
    let (_d, ctx) = rig().await;
    let text = call(&ctx, json!({})).await;
    let noisy: Vec<&str> = text
        .lines()
        .find(|l| l.starts_with("2026-12-12"))
        .expect("the noisy row")
        .split(" · ")
        .collect();
    let counterparty = noisy[2];
    assert!(!counterparty.contains('\n'), "the newline became a space");
    assert_eq!(counterparty.chars().count(), 80, "cut to 80 characters");
    assert!(counterparty.starts_with("Shop "), "{}", counterparty);
    let wide: Vec<&str> = text
        .lines()
        .find(|l| l.starts_with("2026-12-11"))
        .expect("the wide row")
        .split(" · ")
        .collect();
    assert_eq!(wide[2], "ą".repeat(80), "counted in characters, not bytes");
}

#[tokio::test]
async fn a_null_description_does_not_break_the_call() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_tx_null_description(&store, "t1", "a1", "-1.00", "2026-12-10").await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "-2.00",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("the call succeeds");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "two rows, the footer and the gaps line");
    assert_eq!(lines[0], "2026-12-10 · -1.00 BGN · — · —");
    assert_eq!(lines[1], "2026-12-09 · -2.00 BGN · Shop · coffee");
}

#[tokio::test]
async fn own_transfer_rows_are_shown_and_marked() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_tx_transfer(
        &store,
        "t1",
        "a1",
        "50.00",
        "BGN",
        "2026-12-10",
        "Own savings",
    )
    .await;
    insert_tx(
        &store,
        "t2",
        "a1",
        "-2.00",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("Shop"),
        "coffee",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("the call succeeds");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "2026-12-10 · 50.00 BGN · Own savings · — (own transfer)"
    );
    assert_eq!(lines[1], "2026-12-09 · -2.00 BGN · Shop · coffee");
    assert!(
        !text.contains("own transfers excluded"),
        "the listing shows the rows, so its footer does not exclude them: {text}"
    );
}

#[tokio::test]
async fn rows_with_an_unreadable_amount_are_counted_not_silent() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_tx(
        &store,
        "bad",
        "a1",
        "not a number",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Shop"),
        "x",
        None,
    )
    .await;
    insert_tx(
        &store,
        "good",
        "a1",
        "-1.00",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("Shop"),
        "y",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("transactions");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "one row, the count, the footer and the gaps line"
    );
    assert_eq!(lines[0], "2026-12-09 · -1.00 BGN · Shop · y");
    assert_eq!(lines[1], "1 row not shown (unreadable amount)");
}

#[tokio::test]
async fn the_notice_is_plural_for_more_than_one_row() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    insert_tx(
        &store,
        "bad1",
        "a1",
        "nope",
        "BGN",
        "booked",
        Some("2026-12-10"),
        None,
        None,
        Some("Shop"),
        "x",
        None,
    )
    .await;
    insert_tx(
        &store,
        "bad2",
        "a1",
        "alsonot",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("Shop"),
        "y",
        None,
    )
    .await;
    insert_tx(
        &store,
        "good",
        "a1",
        "-1.00",
        "BGN",
        "booked",
        Some("2026-12-08"),
        None,
        None,
        Some("Shop"),
        "z",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15"})),
    )
    .await
    .expect("transactions");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        4,
        "one row, the count, the footer and the gaps line"
    );
    assert_eq!(lines[1], "2 rows not shown (unreadable amount)");
}

#[tokio::test]
async fn the_unreadable_notice_survives_the_row_cap() {
    let dir = tempfile::tempdir().expect("dir");
    let store = Store::open(dir.path()).await.expect("store");
    insert_account(&store, "a1", None, "Main", None, "BGN", None, "active").await;
    for i in 0..60 {
        insert_tx(
            &store,
            &format!("r{i}"),
            "a1",
            "-1.00",
            "BGN",
            "booked",
            Some("2026-12-10"),
            None,
            None,
            Some("P"),
            &format!("row {i}"),
            None,
        )
        .await;
    }
    insert_tx(
        &store,
        "bad",
        "a1",
        "not a number",
        "BGN",
        "booked",
        Some("2026-12-09"),
        None,
        None,
        Some("P"),
        "x",
        None,
    )
    .await;
    let ctx = ctx_from(&store);
    let text = run_tool(
        &ctx,
        "transactions",
        args(json!({"from": "2026-12-01", "to": "2026-12-15", "limit": 50})),
    )
    .await
    .expect("transactions");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        53,
        "50 rows, the notice, the footer and the gaps line"
    );
    assert!(
        lines[50].contains("not shown (unreadable amount)"),
        "{}",
        lines[50]
    );
    assert!(lines[51].starts_with("accounts:"), "{}", lines[51]);
}

#[tokio::test]
async fn the_default_range_is_the_last_thirty_days_and_the_footer_says_what_it_covers() {
    let (_d, ctx) = rig().await;
    let text = run_tool(&ctx, "transactions", args(json!({})))
        .await
        .expect("transactions");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 10, "eight rows, the footer and the gaps line");
    assert!(
        !text.contains("out of range"),
        "the old row is outside the default range"
    );
    assert_eq!(
        lines[8],
        "accounts: Main · range: 2026-11-01–2026-12-20 · pending: marked · \
         currencies: BGN (not converted) · data as of 2026-12-20T10:00:00Z"
    );
    assert_eq!(lines[9], "gaps: Main has data only until 2026-12-19");
}
