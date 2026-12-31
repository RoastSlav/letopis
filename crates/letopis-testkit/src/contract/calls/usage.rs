//! The per-day usage groups: one row per local day, role, provider and model.

use super::call_in;
use crate::contract::FullStore;
use crate::fixtures::{sofia, ts};
use jiff::tz::Offset;
use jiff::tz::TimeZone;
use letopis_core::model::{Cost, Role, Usage};
use letopis_core::ports::UsageRow;
use letopis_core::pricing::CostSource;

/// The rows as one line each — day, role, provider, model, then every count — so a
/// failure shows the whole grouping and the order at once.
fn shown(rows: &[UsageRow]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            format!(
                "{} {} {} {} calls={} failed={} tokens={}/{} usd={} subscription={} unpriced={}",
                row.day,
                row.role,
                row.provider,
                row.model,
                row.calls,
                row.failed,
                row.input_tokens,
                row.output_tokens,
                row.micro_usd,
                row.subscription_calls,
                row.unpriced_calls
            )
        })
        .collect()
}

/// The calls the grouping tests share: two roles, two providers, two models, one
/// failed call, one subscription, one answered `Unpriced`, one before `since` and one
/// exactly at `until`. Europe/Sofia in winter is UTC+2, so the call at
/// `2026-12-08T23:30:00Z` is already the 9th there.
async fn record_usage_calls(s: &impl FullStore) {
    for call in [
        // 23:30 in Sofia on the 8th.
        call_in(
            "2026-12-08T21:30:00Z",
            Role::Chat,
            "openrouter",
            "a-model",
            true,
            Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cost: Cost::MicroUsd(2500),
            }),
            Some(CostSource::Litellm),
        ),
        // 01:30 in Sofia on the 9th: the day moves with the zone.
        call_in(
            "2026-12-08T23:30:00Z",
            Role::Check,
            "openrouter",
            "a-model",
            true,
            Some(Usage {
                input_tokens: Some(4),
                output_tokens: None,
                cost: Cost::MicroUsd(1200),
            }),
            Some(CostSource::ProviderReported),
        ),
        call_in(
            "2026-12-08T23:30:00Z",
            Role::Chat,
            "local",
            "b-model",
            true,
            Some(Usage {
                input_tokens: Some(3),
                output_tokens: Some(2),
                cost: Cost::Subscription,
            }),
            Some(CostSource::ProviderReported),
        ),
        // Failed: no usage, so no tokens and no cost.
        call_in(
            "2026-12-09T09:00:00Z",
            Role::Check,
            "local",
            "b-model",
            false,
            None,
            Some(CostSource::Unpriced),
        ),
        // Answered, nothing could price it.
        call_in(
            "2026-12-09T09:30:00Z",
            Role::Chat,
            "openrouter",
            "a-model",
            true,
            Some(Usage {
                input_tokens: Some(1),
                output_tokens: Some(1),
                cost: Cost::Unknown,
            }),
            Some(CostSource::Unpriced),
        ),
        // Before the window.
        call_in(
            "2026-12-07T21:00:00Z",
            Role::Chat,
            "openrouter",
            "a-model",
            true,
            Some(Usage {
                input_tokens: Some(7),
                output_tokens: Some(7),
                cost: Cost::MicroUsd(9999),
            }),
            Some(CostSource::Manual),
        ),
        // Exactly at `until`: out of the half-open window.
        call_in(
            "2026-12-10T00:00:00Z",
            Role::Chat,
            "openrouter",
            "a-model",
            true,
            Some(Usage {
                input_tokens: Some(8),
                output_tokens: Some(8),
                cost: Cost::MicroUsd(7777),
            }),
            Some(CostSource::Manual),
        ),
    ] {
        s.record(&call).await.unwrap();
    }
}

/// The groups of the window `[2026-12-08, 2026-12-10)`: one row per local day, role,
/// provider and model, newest day first and then by bytes; the day is the local one in
/// the zone asked for, so the same calls group differently under UTC.
pub async fn usage_groups_by_local_day_role_provider_model(s: &impl FullStore) {
    record_usage_calls(s).await;
    let since = ts("2026-12-08T00:00:00Z");
    let until = ts("2026-12-10T00:00:00Z");
    let sofia = s.usage(since, until, &sofia()).await.unwrap();
    assert_eq!(
        shown(&sofia),
        vec![
            "2026-12-09 chat local b-model calls=1 failed=0 tokens=3/2 usd=0 subscription=1 unpriced=0",
            "2026-12-09 chat openrouter a-model calls=1 failed=0 tokens=1/1 usd=0 subscription=0 unpriced=1",
            "2026-12-09 check local b-model calls=1 failed=1 tokens=0/0 usd=0 subscription=0 unpriced=0",
            "2026-12-09 check openrouter a-model calls=1 failed=0 tokens=4/0 usd=1200 subscription=0 unpriced=0",
            "2026-12-08 chat openrouter a-model calls=1 failed=0 tokens=10/5 usd=2500 subscription=0 unpriced=0",
        ],
        "the day is the local one: the 23:30Z call is the 9th in Sofia"
    );
    // The same calls in UTC: the two 23:30Z calls stay on the 8th, so the 9th holds
    // only the morning calls and the 8th gains two rows.
    let utc = s.usage(since, until, &TimeZone::UTC).await.unwrap();
    assert_eq!(
        shown(&utc),
        vec![
            "2026-12-09 chat openrouter a-model calls=1 failed=0 tokens=1/1 usd=0 subscription=0 unpriced=1",
            "2026-12-09 check local b-model calls=1 failed=1 tokens=0/0 usd=0 subscription=0 unpriced=0",
            "2026-12-08 chat local b-model calls=1 failed=0 tokens=3/2 usd=0 subscription=1 unpriced=0",
            "2026-12-08 chat openrouter a-model calls=1 failed=0 tokens=10/5 usd=2500 subscription=0 unpriced=0",
            "2026-12-08 check openrouter a-model calls=1 failed=0 tokens=4/0 usd=1200 subscription=0 unpriced=0",
        ],
        "UTC groups the late-evening calls with the 8th"
    );
}

/// A window with no calls in it is empty, not an error.
pub async fn usage_of_an_empty_window_is_empty(s: &impl FullStore) {
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-10T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    assert!(rows.is_empty());
    record_usage_calls(s).await;
    let outside = s
        .usage(
            ts("2026-12-20T00:00:00Z"),
            ts("2026-12-21T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    assert!(outside.is_empty());
}

/// The window is half-open: a call exactly at `since` is in, one exactly at `until`
/// is out.
pub async fn usage_window_is_half_open(s: &impl FullStore) {
    let priced = |micro: u64| {
        Some(Usage {
            input_tokens: Some(1),
            output_tokens: None,
            cost: Cost::MicroUsd(micro),
        })
    };
    for (at, micro) in [
        ("2026-12-08T00:00:00Z", 11), // exactly at `since`: in
        ("2026-12-10T00:00:00Z", 22), // exactly at `until`: out
    ] {
        s.record(&call_in(
            at,
            Role::QuickPass,
            "test",
            "test-model",
            true,
            priced(micro),
            Some(CostSource::Litellm),
        ))
        .await
        .unwrap();
    }
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-10T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "only the call at `since` is in the window");
    assert_eq!(rows[0].micro_usd, 11);
}

/// Names sort by bytes, not by the database's collation: `B-model`, then `Z`, then
/// `a-model` — upper case first; and `chat` sorts before `check` (`a` before `e`).
pub async fn usage_orders_names_by_bytes(s: &impl FullStore) {
    for (role, model) in [
        (Role::Chat, "B-model"),
        (Role::Chat, "a-model"),
        (Role::Chat, "Z"),
        (Role::Check, "Z"),
    ] {
        s.record(&call_in(
            "2026-12-08T12:00:00Z",
            role,
            "test",
            model,
            true,
            Some(Usage {
                input_tokens: Some(1),
                output_tokens: None,
                cost: Cost::MicroUsd(1),
            }),
            Some(CostSource::Litellm),
        ))
        .await
        .unwrap();
    }
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-09T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    let order: Vec<(String, String)> = rows
        .iter()
        .map(|row| (row.role.clone(), row.model.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            ("chat".to_string(), "B-model".to_string()),
            ("chat".to_string(), "Z".to_string()),
            ("chat".to_string(), "a-model".to_string()),
            ("check".to_string(), "Z".to_string()),
        ],
        "upper case bytes come before lower case ones"
    );
}

/// A zone with no IANA name (`TimeZone::fixed(..)`) groups as UTC in both stores, not
/// at its fixed offset: the 23:30Z call stays on the 8th.
pub async fn usage_in_a_zone_without_a_name_groups_as_utc(s: &impl FullStore) {
    s.record(&call_in(
        "2026-12-08T23:30:00Z",
        Role::QuickPass,
        "test",
        "test-model",
        true,
        Some(Usage {
            input_tokens: Some(1),
            output_tokens: Some(1),
            cost: Cost::MicroUsd(5),
        }),
        Some(CostSource::Litellm),
    ))
    .await
    .unwrap();
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-10T00:00:00Z"),
            &TimeZone::fixed(Offset::constant(2)),
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].day.to_string(),
        "2026-12-08",
        "a nameless zone groups as UTC, not at its +2 offset"
    );
}

/// Token sums take the known counts and leave the unknown ones out: a call with no
/// input count adds 0, not a skip of the whole call.
pub async fn usage_sums_tokens_and_leaves_unknown_counts_out(s: &impl FullStore) {
    s.record(&call_in(
        "2026-12-08T09:00:00Z",
        Role::QuickPass,
        "test",
        "test-model",
        true,
        Some(Usage {
            input_tokens: Some(5),
            output_tokens: None,
            cost: Cost::MicroUsd(1000),
        }),
        Some(CostSource::Litellm),
    ))
    .await
    .unwrap();
    s.record(&call_in(
        "2026-12-08T10:00:00Z",
        Role::QuickPass,
        "test",
        "test-model",
        true,
        Some(Usage {
            input_tokens: None,
            output_tokens: Some(7),
            cost: Cost::Free,
        }),
        Some(CostSource::Local),
    ))
    .await
    .unwrap();
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-09T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].input_tokens, 5);
    assert_eq!(rows[0].output_tokens, 7);
    assert_eq!(rows[0].calls, 2);
    assert_eq!(rows[0].micro_usd, 1000);
}

/// Every call in one group adds up: two priced calls of different amounts, two
/// failures, two subscription calls and two answered unpriced ones, all on the same
/// day with the same role, provider and model. A store that wrote the last call over
/// the group instead of adding to it would show 1, not 8, and no money at all.
pub async fn usage_sums_every_call_in_one_group(s: &impl FullStore) {
    let priced = |micro: u64, input: u32, output: Option<u32>| {
        Some(Usage {
            input_tokens: Some(input),
            output_tokens: output,
            cost: Cost::MicroUsd(micro),
        })
    };
    let covered = || {
        Some(Usage {
            input_tokens: Some(2),
            output_tokens: Some(1),
            cost: Cost::Subscription,
        })
    };
    let unknown = || {
        Some(Usage {
            input_tokens: Some(1),
            output_tokens: Some(1),
            cost: Cost::Unknown,
        })
    };
    for (at, usage, cost_source) in [
        (
            "2026-12-08T09:00:00Z",
            priced(2500, 10, Some(5)),
            CostSource::Litellm,
        ),
        (
            "2026-12-08T10:00:00Z",
            priced(1200, 4, None),
            CostSource::ProviderReported,
        ),
        ("2026-12-08T11:00:00Z", None, CostSource::Unpriced),
        ("2026-12-08T12:00:00Z", None, CostSource::Unpriced),
        (
            "2026-12-08T13:00:00Z",
            covered(),
            CostSource::ProviderReported,
        ),
        (
            "2026-12-08T14:00:00Z",
            covered(),
            CostSource::ProviderReported,
        ),
        ("2026-12-08T15:00:00Z", unknown(), CostSource::Unpriced),
        ("2026-12-08T16:00:00Z", unknown(), CostSource::Unpriced),
    ] {
        s.record(&call_in(
            at,
            Role::QuickPass,
            "test",
            "test-model",
            usage.is_some(),
            usage,
            Some(cost_source),
        ))
        .await
        .unwrap();
    }
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-09T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "every call is in the one group");
    let row = &rows[0];
    assert_eq!(row.calls, 8, "all eight calls count");
    assert_eq!(row.failed, 2, "the two that never answered");
    assert_eq!(row.input_tokens, 20);
    assert_eq!(row.output_tokens, 9);
    assert_eq!(row.micro_usd, 3700, "2500 + 1200");
    assert_eq!(row.subscription_calls, 2);
    assert_eq!(row.unpriced_calls, 2, "the two that answered, unpriced");
}

/// Providers are their own grouping key: the same day, role and model under two
/// providers stay two rows, in byte order — `B-prov` before `a-prov`.
pub async fn usage_groups_providers_apart(s: &impl FullStore) {
    for provider in ["B-prov", "a-prov"] {
        s.record(&call_in(
            "2026-12-08T12:00:00Z",
            Role::QuickPass,
            provider,
            "test-model",
            true,
            Some(Usage {
                input_tokens: Some(1),
                output_tokens: None,
                cost: Cost::MicroUsd(1),
            }),
            Some(CostSource::Litellm),
        ))
        .await
        .unwrap();
    }
    let rows = s
        .usage(
            ts("2026-12-08T00:00:00Z"),
            ts("2026-12-09T00:00:00Z"),
            &sofia(),
        )
        .await
        .unwrap();
    let providers: Vec<&str> = rows.iter().map(|row| row.provider.as_str()).collect();
    assert_eq!(providers, vec!["B-prov", "a-prov"], "one row per provider");
}
