//! The monthly budget: the soft warning once a month, the opt-in hard
//! cap's verdicts (over the cap, the background reserve, the unmeasurable month), the
//! local-time month boundary, and the capture job's retry on the typed refusal.
//! Over the in-memory store, the fake clock and a recording chat. No network.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::fakes::RecordingNotifier;
use common::{Testbed, process_job};
use jiff::SignedDuration;
use letopis_core::capture::CaptureStatus;
use letopis_core::chat::ChannelRef;
use letopis_core::error::{ModelError, StoreError};
use letopis_core::item::Sensitivity;
use letopis_core::model::{Cost, ModelCall, Role, Usage};
use letopis_core::ports::{BudgetGate, BudgetRefusal, Clock, KvStore, ModelCallLog};
use letopis_core::pricing::CostSource;
use letopis_engine::budget::{BudgetGuard, BudgetSettings, WARNED_PREFIX, is_budget_refusal};
use letopis_engine::error::EngineError;
use letopis_engine::process::ProcessCapture;
use letopis_engine::worker::{JobFailure, JobHandler};
use serde_json::json;
use std::sync::Arc;

/// The settings under test: the design defaults — a $20 soft number and a 0.2
/// background reserve — with the hard cap as given.
fn settings(monthly_usd: f64, hard_cap: bool) -> BudgetSettings {
    BudgetSettings {
        monthly_usd,
        hard_cap,
        background_reserve: 0.2,
    }
}

/// A guard over the testbed with the settings and a recording notifier on the user's
/// channel.
fn guard(tb: &Testbed, settings: BudgetSettings) -> (Arc<BudgetGuard>, Arc<RecordingNotifier>) {
    let notifier = Arc::new(RecordingNotifier::default());
    let guard = Arc::new(BudgetGuard::new(
        tb.store.clone(),
        tb.clock.clone(),
        tb.chat.clone(),
        Some(notifier.clone()),
        vec![ChannelRef("dm".to_string())],
        settings,
    ));
    (guard, notifier)
}

/// One recorded call: `at`, the cost, and where it came from.
fn call(at: &str, cost: Cost, cost_source: Option<CostSource>) -> ModelCall {
    ModelCall {
        id: uuid::Uuid::now_v7(),
        role: Role::QuickPass,
        provider: "test".to_string(),
        model: "test-model".to_string(),
        ok: true,
        error: None,
        usage: Some(Usage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cost,
        }),
        cost_source,
        duration_ms: 10,
        sensitivity: Sensitivity::Normal,
        at: at.parse().unwrap(),
    }
}

/// Test 1 (soft mode): spend past 80% of the soft number warns once — chat and push —
/// and not twice in the month; nothing is refused.
#[tokio::test]
async fn soft_mode_warns_once_past_eighty_percent() {
    let tb = Testbed::new();
    let (guard, notifier) = guard(&tb, settings(20.0, false));
    // One priced call takes the month to $16.20 of $20 (81%).
    let spent = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(16_200_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&spent).await.unwrap();
    guard.note_call(&spent).await;

    // The warning: one chat message to the home channel, one push, the month marked.
    let sent = tb.chat.sent_texts();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0], "Cloud spend this month: $16.20 of $20 (81%).");
    let pushes = notifier.pushes();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].body, sent[0]);
    let marked = tb
        .store
        .kv_get(&format!("{WARNED_PREFIX}2026-12"))
        .await
        .unwrap();
    assert!(marked.is_some(), "the month is marked as warned");
    // The mark carries the line itself, so the morning message can echo it.
    assert_eq!(
        marked.as_ref().unwrap()["text"],
        json!("Cloud spend this month: $16.20 of $20 (81%).")
    );

    // A second call in the same month: no second warning, and nothing is refused.
    let more = call(
        "2026-12-08T11:00:00Z",
        Cost::MicroUsd(500_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&more).await.unwrap();
    guard.note_call(&more).await;
    assert_eq!(
        tb.chat.sent_texts().len(),
        1,
        "the warning goes out once a month"
    );
    assert_eq!(notifier.pushes().len(), 1);
    assert!(
        guard.cloud_verdict(Role::QuickPass).await.is_none(),
        "soft mode refuses nothing"
    );
}

/// The month's `warned` flag keeps `check_warning` from reading the
/// `kv` key on every call past 80% — once the month is marked in this process, the
/// flag says so, and a cleared key does not re-arm the warning within the month.
#[tokio::test]
async fn the_warned_flag_skips_the_kv_read() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, false));
    // Past 80%: the warning goes out and the month is marked.
    let spent = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(16_200_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&spent).await.unwrap();
    guard.note_call(&spent).await;
    assert_eq!(tb.chat.sent_texts().len(), 1);
    // The mark is gone (an operator cleared it): the flag still says the month was
    // warned — no second warning, and no `kv` read to find out.
    tb.store
        .kv_delete(&format!("{WARNED_PREFIX}2026-12"))
        .await
        .unwrap();
    let more = call(
        "2026-12-08T11:00:00Z",
        Cost::MicroUsd(500_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&more).await.unwrap();
    guard.note_call(&more).await;
    assert_eq!(
        tb.chat.sent_texts().len(),
        1,
        "the flag suppressed the second warning"
    );
}

/// Test 2 (hard mode): over the cap the cloud verdict refuses, for every role; under
/// it, it allows. (The router turns a refused cloud call into the typed error and
/// falls back to a local model — tested in the llm crate; the capture job's retry is
/// below.)
#[tokio::test]
async fn hard_mode_refuses_cloud_over_the_cap() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, true));
    // Under the cap ($5 of $20): allowed.
    let small = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(5_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&small).await.unwrap();
    guard.note_call(&small).await;
    assert!(guard.cloud_verdict(Role::QuickPass).await.is_none());
    // Over the cap ($25 of $20): refused for the interactive and the background role.
    let big = call(
        "2026-12-08T10:00:00Z",
        Cost::MicroUsd(20_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&big).await.unwrap();
    guard.note_call(&big).await;
    assert_eq!(
        guard.cloud_verdict(Role::QuickPass).await,
        Some(BudgetRefusal::OverCap)
    );
    assert_eq!(
        guard.cloud_verdict(Role::Tidy).await,
        Some(BudgetRefusal::OverCap)
    );
}

/// The background reserve — at 85% ($17 of $20) a `Tidy` call is refused (the
/// background threshold is $20 × (1 − 0.2) = $16), a `QuickPass` call is allowed.
#[tokio::test]
async fn the_background_reserve_refuses_tidy_earlier() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, true));
    let spent = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(17_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&spent).await.unwrap();
    guard.note_call(&spent).await;
    assert_eq!(
        guard.cloud_verdict(Role::Tidy).await,
        Some(BudgetRefusal::OverCap),
        "85% is past the background threshold of 80%"
    );
    assert!(
        guard.cloud_verdict(Role::QuickPass).await.is_none(),
        "85% is under the cap"
    );
}

/// An unpriced cloud call this month makes the month unmeasurable — in hard
/// mode cloud calls are refused (fail-closed), for every role. (Local calls stay
/// allowed: the router never asks the gate about them — tested in the llm crate.)
#[tokio::test]
async fn an_unpriced_month_refuses_cloud_fail_closed() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, true));
    let unpriced = call(
        "2026-12-08T09:00:00Z",
        Cost::Unknown,
        Some(CostSource::Unpriced),
    );
    tb.store.record(&unpriced).await.unwrap();
    guard.note_call(&unpriced).await;
    assert_eq!(
        guard.cloud_verdict(Role::QuickPass).await,
        Some(BudgetRefusal::Unmeasurable)
    );
    assert_eq!(
        guard.cloud_verdict(Role::Tidy).await,
        Some(BudgetRefusal::Unmeasurable)
    );
}

/// A call the last read already saw — its start is at or before
/// the refresh — is not added again. A refresh between the write and the note
/// (another call's note or a verdict) would otherwise double-count the call for
/// up to the cache's five minutes.
#[tokio::test]
async fn a_call_the_refresh_already_saw_is_not_counted_twice() {
    let tb = Testbed::new(); // the clock is 2026-12-08 10:00 UTC
    let (guard, _) = guard(&tb, settings(20.0, true));
    // One $9 call, noted: the cache holds it, refreshed at 10:00.
    let a = call(
        "2026-12-08T10:00:00Z",
        Cost::MicroUsd(9_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&a).await.unwrap();
    guard.note_call(&a).await;
    // Six minutes later the cache is stale; a second $9 call lands and is noted:
    // the refresh reads the store (both calls) and replaces the total with 18.
    tb.clock.advance(SignedDuration::from_mins(6));
    let b = call(
        "2026-12-08T10:06:00Z",
        Cost::MicroUsd(9_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&b).await.unwrap();
    guard.note_call(&b).await;
    // The first call is noted again — late, after the refresh already saw it:
    // its start (10:00) is at or before the refresh (10:06), so it is not added.
    guard.note_call(&a).await;
    // 9 + 9 = 18 of 20: still under the cap — a double count (27) would refuse.
    assert!(
        guard.cloud_verdict(Role::QuickPass).await.is_none(),
        "the call the refresh already saw was not counted twice"
    );
}

/// Only answered unpriced calls make the month unmeasurable — a
/// call that reached the provider but failed (a timeout) is noted for the
/// /status line, and cloud calls stay allowed (unpriced *responses*). An
/// answered unpriced call still refuses (test 4).
#[tokio::test]
async fn a_failed_unpriced_call_does_not_make_the_month_unmeasurable() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, true));
    // One failed, unpriced attempt: noted on the gate...
    let failed = ModelCall {
        ok: false,
        error: Some("timed out".to_string()),
        usage: None,
        cost_source: Some(CostSource::Unpriced),
        ..call(
            "2026-12-08T09:00:00Z",
            Cost::Unknown,
            Some(CostSource::Unpriced),
        )
    };
    tb.store.record(&failed).await.unwrap();
    guard.note_call(&failed).await;
    // ...and the month is still measurable: cloud calls are allowed.
    assert!(
        guard.cloud_verdict(Role::QuickPass).await.is_none(),
        "a failed attempt does not make the month unmeasurable"
    );
    // An answered unpriced call, though, does (test 4): the next verdict refuses.
    let unpriced = call(
        "2026-12-08T10:00:00Z",
        Cost::Unknown,
        Some(CostSource::Unpriced),
    );
    tb.store.record(&unpriced).await.unwrap();
    guard.note_call(&unpriced).await;
    assert_eq!(
        guard.cloud_verdict(Role::QuickPass).await,
        Some(BudgetRefusal::Unmeasurable)
    );
}

/// The month boundary is the local one — December's spend does not count in
/// January, and the warning key is per month, so the new month warns again.
#[tokio::test]
async fn the_month_boundary_is_local() {
    let tb = Testbed::new(); // the clock is 2026-12-08 10:00 UTC (12:00 in Sofia)
    let (guard, _) = guard(&tb, settings(20.0, false));
    // December: a call past 80% warns (the soft mode still warns).
    let december = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(16_200_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&december).await.unwrap();
    guard.note_call(&december).await;
    assert_eq!(tb.chat.sent_texts().len(), 1);

    // January (local): the clock moves past the local month boundary.
    tb.clock.set("2027-01-05T09:00:00Z".parse().unwrap());
    let january = call(
        "2027-01-05T09:00:00Z",
        Cost::MicroUsd(1_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&january).await.unwrap();
    guard.note_call(&january).await;
    // December's $16.20 is not January's spend: $1.00 is far below the warning.
    assert_eq!(
        tb.chat.sent_texts().len(),
        1,
        "December's spend does not carry over"
    );
    assert!(
        tb.store
            .kv_get(&format!("{WARNED_PREFIX}2027-01"))
            .await
            .unwrap()
            .is_none(),
        "January has not been warned yet"
    );

    // A January call past 80% warns again — the new month's key, January's spend.
    let more = call(
        "2027-01-06T09:00:00Z",
        Cost::MicroUsd(16_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&more).await.unwrap();
    guard.note_call(&more).await;
    assert_eq!(tb.chat.sent_texts().len(), 2, "the new month warns again");
    assert!(
        tb.store
            .kv_get(&format!("{WARNED_PREFIX}2027-01"))
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        tb.chat.sent_texts()[1],
        "Cloud spend this month: $17.00 of $20 (85%)."
    );
}

/// The month boundary is the user's midnight, not UTC's — a call at
/// `2026-12-31T22:30Z` is already January in Europe/Sofia (UTC+2) and counts for
/// January, not December: December's spend does not carry over, and the new month
/// gets its own warning and its own key.
#[tokio::test]
async fn the_boundary_crosses_local_midnight_not_utc() {
    let tb = Testbed::new();
    let (guard, _) = guard(&tb, settings(20.0, false));
    // 2026-12-31T20:00Z is 22:00 in Sofia — still December locally. A $16.20 call
    // past 80% warns and marks December.
    tb.clock.set("2026-12-31T20:00:00Z".parse().unwrap());
    let december = call(
        "2026-12-31T20:00:00Z",
        Cost::MicroUsd(16_200_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&december).await.unwrap();
    guard.note_call(&december).await;
    assert_eq!(tb.chat.sent_texts().len(), 1);
    assert_eq!(
        tb.chat.sent_texts()[0],
        "Cloud spend this month: $16.20 of $20 (81%)."
    );

    // 2026-12-31T22:30Z is 00:30 on 2027-01-01 in Sofia — January locally, still
    // December in UTC. A $16.00 call lands: it counts for January ($16.00 of $20,
    // 80%), not for December ($32.20 would be 161%, and December is already marked
    // so no second warning would go out — the test would see only one message).
    tb.clock.set("2026-12-31T22:30:00Z".parse().unwrap());
    let january = call(
        "2026-12-31T22:30:00Z",
        Cost::MicroUsd(16_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&january).await.unwrap();
    guard.note_call(&january).await;
    assert_eq!(
        tb.chat.sent_texts().len(),
        2,
        "January warned on its own — December's spend did not carry over"
    );
    assert_eq!(
        tb.chat.sent_texts()[1],
        "Cloud spend this month: $16.00 of $20 (80%)."
    );
    // The keys are per local month: January is marked, December keeps its mark.
    assert!(
        tb.store
            .kv_get(&format!("{WARNED_PREFIX}2027-01"))
            .await
            .unwrap()
            .is_some(),
        "January is marked"
    );
    assert!(
        tb.store
            .kv_get(&format!("{WARNED_PREFIX}2026-12"))
            .await
            .unwrap()
            .is_some(),
        "December keeps its mark"
    );
}

/// A call whose store write failed still counts in the running
/// total until the next refresh replaces it with the store's truth — which then
/// drops the call.
#[tokio::test]
async fn a_call_with_a_failed_store_write_counts_until_the_next_refresh() {
    let tb = Testbed::new(); // the clock is 2026-12-08 10:00 UTC
    let (guard, _) = guard(&tb, settings(20.0, true));
    // A recorded $5 call: the cache holds it, refreshed at 10:00.
    let recorded = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(5_000_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&recorded).await.unwrap();
    guard.note_call(&recorded).await;
    // A $25 call whose store write failed: the router noted it, but the store
    // never got it — it still counts, and the month is over the cap.
    let lost = call(
        "2026-12-08T10:00:00Z",
        Cost::MicroUsd(25_000_000),
        Some(CostSource::Litellm),
    );
    guard.note_call(&lost).await;
    assert_eq!(
        guard.cloud_verdict(Role::QuickPass).await,
        Some(BudgetRefusal::OverCap),
        "the call with the failed write still counts"
    );
    // Six minutes later the cache is stale: the next read is the store's truth,
    // which drops the lost call — the month is back under the cap.
    tb.clock.advance(SignedDuration::from_mins(6));
    assert!(
        guard.cloud_verdict(Role::QuickPass).await.is_none(),
        "the store's truth dropped the call with the failed write"
    );
}

/// A budget refusal makes the capture job wait — `Wait` an
/// hour out, the capture stays `Enriched`, nothing is sent and
/// nothing fails.
#[tokio::test]
async fn a_budget_refusal_makes_the_capture_job_wait() {
    let tb = Testbed::new();
    tb.models.fail(
        Role::QuickPass,
        ModelError::BudgetSpent {
            detail: "the monthly budget refused the cloud calls".to_string(),
        },
    );
    let id = tb.save_enriched_capture("remind me to call Ivan").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler.run(&process_job(id, 1, 5)).await;

    // The job waits an hour out, without burning an attempt.
    let expected = tb
        .clock
        .now()
        .checked_add(letopis_engine::budget::BUDGET_WAIT)
        .unwrap();
    assert!(
        matches!(result, Err(JobFailure::Wait(at)) if at == expected),
        "{result:?}"
    );
    assert_eq!(
        tb.load(id).await.status,
        CaptureStatus::Enriched,
        "the capture waits in the queue, it does not fail"
    );
    assert!(tb.chat.sent().is_empty());
}

/// Even on the last attempt (`attempt == max_attempts`) a budget
/// refusal reschedules the capture — it is not failed and its attempt count is
/// untouched (the handler does not touch it; the store's `reschedule` keeps it).
#[tokio::test]
async fn a_capture_refused_on_the_last_attempt_waits_not_fails() {
    let tb = Testbed::new();
    tb.models.fail(
        Role::QuickPass,
        ModelError::BudgetSpent {
            detail: "the monthly budget refused the cloud calls".to_string(),
        },
    );
    let id = tb.save_enriched_capture("remind me to call Ivan").await;

    let handler = ProcessCapture::new(tb.deps(), None);
    let result = handler.run(&process_job(id, 5, 5)).await;

    assert!(matches!(result, Err(JobFailure::Wait(_))), "{result:?}");
    assert_eq!(
        tb.load(id).await.status,
        CaptureStatus::Enriched,
        "rescheduled, not failed"
    );
    assert!(
        tb.chat.sent().is_empty(),
        "the user is not told of a failure"
    );
}

/// The typed refusal is recognisable for the job handlers and the dream modules.
#[test]
fn the_budget_refusal_is_recognisable() {
    let refusal = EngineError::Model(ModelError::BudgetSpent {
        detail: "over the cap".to_string(),
    });
    assert!(is_budget_refusal(&refusal));
    let other = EngineError::Model(ModelError::Call("network".to_string()));
    assert!(!is_budget_refusal(&other));
    let store = EngineError::Store(StoreError::Backend("down".to_string()));
    assert!(!is_budget_refusal(&store));
}

/// The budget warning goes to the second home when the first is down.
#[tokio::test]
async fn the_warning_falls_through_to_the_next_home() {
    let tb = Testbed::new();
    tb.chat.fail_channel("down:owner");
    let guard = Arc::new(BudgetGuard::new(
        tb.store.clone(),
        tb.clock.clone(),
        tb.chat.clone(),
        None,
        vec![
            ChannelRef("down:owner".to_string()),
            ChannelRef("dm".to_string()),
        ],
        settings(20.0, false),
    ));
    let spent = call(
        "2026-12-08T09:00:00Z",
        Cost::MicroUsd(16_200_000),
        Some(CostSource::Litellm),
    );
    tb.store.record(&spent).await.unwrap();
    guard.note_call(&spent).await;
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel.0, "dm");
}
