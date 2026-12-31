//! Tool argument validation: dates, ranges, accounts, amounts, limits and the cleaning of
//! untrusted bank text.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use common::{FakeProvider, insert_account};
use jiff::{ToSpan, civil::Date, tz::TimeZone};
use letopis_finance::commands::Ctx;
use letopis_finance::store::Store;
use letopis_finance::tools::{
    Account, DEFAULT_RANGE_DAYS, DEFAULT_ROWS, MAX_ROWS, all_accounts, arg_date, arg_decimal,
    arg_limit, arg_text, assemble, clean_text, covered_accounts, date_range, money, pick_account,
    reject_unknown,
};
use letopis_finance::{Config, FixedClock};
use serde_json::{Map, Value, json};

const NOW: &str = "2026-12-20T10:00:00Z";

fn args(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("object")
}

fn day(s: &str) -> Date {
    s.parse().expect("date")
}

async fn ctx_for(dir: &std::path::Path) -> Ctx {
    let config =
        Config::from_map(common::test_config().as_object().expect("config")).expect("config");
    Ctx {
        config,
        provider: Arc::new(FakeProvider::default()),
        store: Store::open(dir).await.expect("store"),
        clock: Arc::new(FixedClock::new(NOW.parse().expect("time"))),
        tz: TimeZone::get("Europe/Sofia").expect("tz"),
        captures: None,
    }
}

fn account(id: &str, label: Option<&str>, name: &str) -> Account {
    Account {
        id: id.into(),
        label: label.map(str::to_owned),
        name: name.into(),
        iban_masked: None,
        currency: "BGN".into(),
        kind: None,
        status: "active".into(),
    }
}

#[test]
fn unknown_arguments_are_refused_and_an_empty_object_is_fine() {
    let known = ["from", "to", "account"];
    assert!(reject_unknown(&args(json!({})), &known).is_ok());
    let e = reject_unknown(&args(json!({"account": "a", "bogus": 1})), &known)
        .expect_err("unknown key");
    assert!(e.message.contains("bogus"), "{}", e.message);
}

#[test]
fn numbers_and_strings_are_both_accepted_for_amounts_and_limits() {
    assert_eq!(
        arg_text(&args(json!({"a": "7"})), "a")
            .expect("text")
            .as_deref(),
        Some("7")
    );
    assert_eq!(
        arg_text(&args(json!({"a": 7})), "a")
            .expect("text")
            .as_deref(),
        Some("7")
    );
    assert!(arg_text(&args(json!({"a": true})), "a").is_err());
    assert_eq!(
        arg_decimal(&args(json!({"a": "12.30"})), "a")
            .expect("decimal")
            .expect("present"),
        "12.30".parse().expect("amount")
    );
    assert!(arg_decimal(&args(json!({"a": "abc"})), "a").is_err());
    assert_eq!(
        arg_limit(&args(json!({})), "limit").expect("limit"),
        DEFAULT_ROWS
    );
    assert_eq!(
        arg_limit(&args(json!({"limit": 30})), "limit").expect("limit"),
        30
    );
    assert_eq!(
        arg_limit(&args(json!({"limit": "60"})), "limit").expect("limit"),
        MAX_ROWS,
        "a limit is capped at 50"
    );
    assert!(arg_limit(&args(json!({"limit": "0"})), "limit").is_err());
    assert!(arg_limit(&args(json!({"limit": -1})), "limit").is_err());
    assert!(arg_limit(&args(json!({"limit": "abc"})), "limit").is_err());
}

#[test]
fn dates_are_exactly_yyyy_mm_dd() {
    assert_eq!(
        arg_date(&args(json!({"d": "2026-12-01"})), "d").expect("date"),
        Some(day("2026-12-01"))
    );
    assert!(
        arg_date(&args(json!({"d": "2026-01-05T10:00"})), "d").is_err(),
        "a date with a time is refused"
    );
    assert!(
        arg_date(&args(json!({"d": "2026-1-5"})), "d").is_err(),
        "a date that is not exactly YYYY-MM-DD is refused"
    );
}

#[tokio::test]
async fn dates_and_ranges_are_checked() {
    assert_eq!(
        arg_date(&args(json!({"d": "2026-12-01"})), "d").expect("date"),
        Some(day("2026-12-01"))
    );
    assert!(arg_date(&args(json!({"d": "01.12.2026"})), "d").is_err());
    assert!(arg_date(&args(json!({"d": "2026-13-40"})), "d").is_err());
    let dir = tempfile::tempdir().expect("dir");
    let ctx = ctx_for(dir.path()).await;
    assert!(
        date_range(&ctx, Some(day("2026-12-02")), Some(day("2026-12-01")))
            .expect_err("from > to")
            .message
            .contains("from` is after `to")
    );
    // A four-year range is over three years; exactly three is not.
    assert!(
        date_range(&ctx, Some(day("2022-01-01")), Some(day("2026-01-01")))
            .expect_err("4 years")
            .message
            .contains("over 3 years")
    );
    assert!(date_range(&ctx, Some(day("2023-01-01")), Some(day("2026-01-01"))).is_ok());
    // The default is the last 30 days up to today in the plugin's zone.
    let (from, to) = date_range(&ctx, None, None).expect("default range");
    assert_eq!(to, day("2026-12-20"));
    assert_eq!(
        from,
        to.checked_sub(DEFAULT_RANGE_DAYS.days()).expect("from")
    );
    assert_eq!(from.to_string(), "2026-11-20");
}

#[tokio::test]
async fn accounts_match_the_number_first_then_label_or_name() {
    let accounts = vec![
        account("a1", Some("Main"), "Main account"),
        account("a2", None, "Savings"),
    ];
    assert_eq!(pick_account(&accounts, "2").expect("by number").id, "a2");
    assert_eq!(
        pick_account(&accounts, "main").expect("label, lower").id,
        "a1"
    );
    assert_eq!(
        pick_account(&accounts, "MAIN ACCOUNT")
            .expect("name, upper")
            .id,
        "a1"
    );
    assert!(pick_account(&accounts, "nope").is_err());
    assert!(
        pick_account(&accounts, "9").is_err(),
        "a number out of range"
    );
    assert!(pick_account(&accounts, "0").is_err());
}

#[tokio::test]
async fn covered_accounts_are_active_by_default_and_the_named_one_when_asked() {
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
    insert_account(&store, "a2", None, "Savings", None, "BGN", None, "archived").await;
    let ctx = ctx_for(dir.path()).await;
    let all = all_accounts(&ctx).await.expect("all");
    assert_eq!((all[0].id.as_str(), all[1].id.as_str()), ("a1", "a2"));
    let active = covered_accounts(&ctx, None).await.expect("active");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, "a1");
    let named = covered_accounts(&ctx, Some("Savings"))
        .await
        .expect("named");
    assert_eq!(named[0].id, "a2", "an archived account counts when named");
    assert!(covered_accounts(&ctx, Some("nope")).await.is_err());
    drop(dir);
}

#[test]
fn untrusted_text_is_cleaned_and_cut_to_eighty_characters() {
    assert_eq!(clean_text("Shop\n\tLine\u{200B}  more"), "Shop Line more");
    let long: String = "x".repeat(200);
    assert_eq!(clean_text(&long).chars().count(), 80);
    // Counted in characters, not bytes: multi-byte text survives the cut.
    let wide: String = "ą".repeat(100);
    let cleaned = clean_text(&wide);
    assert_eq!(cleaned.chars().count(), 80);
    assert!(cleaned.chars().all(|c| c == 'ą'));
    // Control, format, unassigned, private use and variation selectors each become a space.
    assert_eq!(
        clean_text("a\u{E0041}b\u{2067}c\u{FE0F}d\u{0007}e"),
        "a b c d e"
    );
}

#[test]
fn money_prints_two_decimals_rounded_half_away_from_zero_and_never_minus_zero() {
    assert_eq!(
        money("-12.304".parse().expect("amount"), "BGN"),
        "-12.30 BGN"
    );
    assert_eq!(money("12.3".parse().expect("amount"), "BGN"), "12.30 BGN");
    assert_eq!(money("0.005".parse().expect("amount"), "BGN"), "0.01 BGN");
    assert_eq!(money("-0.001".parse().expect("amount"), "BGN"), "0.00 BGN");
    assert_eq!(money("-2.5".parse().expect("amount"), "EUR"), "-2.50 EUR");
}

#[test]
fn the_answer_keeps_the_footer_and_stays_under_twelve_kib() {
    let rows: Vec<String> = (0..60).map(|i| format!("row {i}")).collect();
    let text = assemble(rows, None, "footer");
    assert_eq!(text.lines().count(), 51, "at most 50 rows, footer kept");
    assert_eq!(text.lines().last(), Some("footer"));
    let big: Vec<String> = (0..200)
        .map(|i| format!("row {i} {}", "y".repeat(90)))
        .collect();
    let text = assemble(big, Some("notice line".into()), "footer");
    assert!(text.len() <= 12 * 1024, "{} bytes", text.len());
    assert_eq!(text.lines().last(), Some("footer"));
    assert!(
        text.lines().any(|l| l == "notice line"),
        "the notice is never trimmed, only data rows are"
    );
    assert!(text.lines().count() > 2, "some rows survive");
}
