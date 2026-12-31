//! `/status` shows this month's cloud spend and the count of unpriced calls, over
//! the in-memory store. No network.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::chat::Command;
use letopis_core::item::Sensitivity;
use letopis_core::model::{Cost, ModelCall, Role, Usage};
use letopis_core::ports::ModelCallLog;
use letopis_core::pricing::CostSource;
use letopis_engine::commands::Commands;

/// A command with no options.
fn cmd(name: &str) -> Command {
    Command {
        name: name.to_string(),
        options: Vec::new(),
    }
}

/// One recorded call, at `at`, with the given usage and cost source.
fn call(at: &str, usage: Option<Usage>, cost_source: Option<CostSource>) -> ModelCall {
    ModelCall {
        id: uuid::Uuid::now_v7(),
        role: Role::QuickPass,
        provider: "test".to_string(),
        model: "test-model".to_string(),
        ok: usage.is_some(),
        error: None,
        usage,
        cost_source,
        duration_ms: 10,
        sensitivity: Sensitivity::Normal,
        at: at.parse().unwrap(),
    }
}

/// A priced call, a call nothing could price, and a priced call from last month: the
/// line counts this month only, and the spend is the sum of the priced rows.
#[tokio::test]
async fn status_shows_month_spend_and_unpriced_count() {
    let tb = Testbed::new();
    // The testbed clock is 2026-12-08 10:00 UTC (12:00 in Sofia); the month starts at
    // midnight local, 2026-11-30 22:00 UTC.
    tb.store
        .record(&call(
            "2026-12-08T09:00:00Z",
            Some(Usage {
                input_tokens: Some(100),
                output_tokens: Some(50),
                cost: Cost::MicroUsd(1_234_567),
            }),
            Some(CostSource::ProviderReported),
        ))
        .await
        .unwrap();
    tb.store
        .record(&call(
            "2026-12-05T09:00:00Z",
            Some(Usage {
                input_tokens: Some(10),
                output_tokens: None,
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ))
        .await
        .unwrap();
    // Last month (before 22:00 UTC on 2026-11-30): not counted.
    tb.store
        .record(&call(
            "2026-11-30T20:00:00Z",
            Some(Usage {
                input_tokens: Some(10),
                output_tokens: None,
                cost: Cost::MicroUsd(9_999_999),
            }),
            Some(CostSource::Manual),
        ))
        .await
        .unwrap();

    let reply = Commands::new(tb.deps()).run(&cmd("status")).await.unwrap();
    // One unpriced call is singular.
    assert!(
        reply
            .text
            .contains("cloud spend this month: $1.23, 1 unpriced call"),
        "{}",
        reply.text
    );
    assert!(
        !reply.text.contains("1 unpriced calls"),
        "the singular form is used: {}",
        reply.text
    );
}

/// Two unpriced calls are plural.
#[tokio::test]
async fn status_counts_plural_unpriced() {
    let tb = Testbed::new();
    for at in ["2026-12-05T09:00:00Z", "2026-12-06T09:00:00Z"] {
        tb.store
            .record(&call(
                at,
                Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: None,
                    cost: Cost::Unknown,
                }),
                Some(CostSource::Unpriced),
            ))
            .await
            .unwrap();
    }
    let reply = Commands::new(tb.deps()).run(&cmd("status")).await.unwrap();
    assert!(
        reply
            .text
            .contains("cloud spend this month: $0.00, 2 unpriced calls"),
        "{}",
        reply.text
    );
}

/// Failed-but-reached attempts are shown separately —
/// "2 unpriced calls, 1 failed attempt" — next to the answered ones.
#[tokio::test]
async fn status_shows_failed_attempts_separately() {
    let tb = Testbed::new();
    for at in ["2026-12-05T09:00:00Z", "2026-12-06T09:00:00Z"] {
        tb.store
            .record(&call(
                at,
                Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: None,
                    cost: Cost::Unknown,
                }),
                Some(CostSource::Unpriced),
            ))
            .await
            .unwrap();
    }
    // One failed attempt that reached the provider: no usage, so `ok = false`.
    tb.store
        .record(&call(
            "2026-12-07T09:00:00Z",
            None,
            Some(CostSource::Unpriced),
        ))
        .await
        .unwrap();
    let reply = Commands::new(tb.deps()).run(&cmd("status")).await.unwrap();
    assert!(
        reply
            .text
            .contains("cloud spend this month: $0.00, 2 unpriced calls, 1 failed attempt"),
        "{}",
        reply.text
    );
}

/// With no calls at all the line is there, at zero.
#[tokio::test]
async fn status_shows_zero_without_calls() {
    let tb = Testbed::new();
    let reply = Commands::new(tb.deps()).run(&cmd("status")).await.unwrap();
    assert!(
        reply
            .text
            .contains("cloud spend this month: $0.00, 0 unpriced calls"),
        "{}",
        reply.text
    );
}
