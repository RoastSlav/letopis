//! Contract: the model-call log and the spend stats.

use letopis_core::item::Sensitivity;
use letopis_core::model::{Cost, ModelCall, Role, Usage};
use letopis_core::pricing::CostSource;

use super::FullStore;
use crate::fixtures::ts;

mod usage;
pub use usage::{
    usage_groups_by_local_day_role_provider_model, usage_groups_providers_apart,
    usage_in_a_zone_without_a_name_groups_as_utc, usage_of_an_empty_window_is_empty,
    usage_orders_names_by_bytes, usage_sums_every_call_in_one_group,
    usage_sums_tokens_and_leaves_unknown_counts_out, usage_window_is_half_open,
};

/// One recorded call: at `at`, with the given usage and cost source.
fn call(at: &str, usage: Option<Usage>, cost_source: Option<CostSource>) -> ModelCall {
    call_in(
        at,
        Role::QuickPass,
        "test",
        "test-model",
        usage.is_some(),
        usage,
        cost_source,
    )
}

/// One recorded call, with its role, provider, model and outcome spelled out: the
/// usage reads group by those, so a test needs to set them.
pub(crate) fn call_in(
    at: &str,
    role: Role,
    provider: &str,
    model: &str,
    ok: bool,
    usage: Option<Usage>,
    cost_source: Option<CostSource>,
) -> ModelCall {
    ModelCall {
        id: uuid::Uuid::now_v7(),
        role,
        provider: provider.to_string(),
        model: model.to_string(),
        ok,
        error: None,
        usage,
        cost_source,
        duration_ms: 10,
        sensitivity: Sensitivity::Normal,
        at: ts(at),
    }
}

/// The spend sums the priced calls at or after `since` and counts the unpriced ones;
/// calls before the window do not count (the monthly report and the budget
/// warning read it with the local month's start). Only
/// answered unpriced calls count towards `unpriced`; failed attempts that reached
/// the provider count as `failed_unpriced`.
pub async fn call_spend_sums_priced_and_counts_unpriced(s: &impl FullStore) {
    s.record(&call(
        "2026-12-08T09:00:00Z",
        Some(Usage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cost: Cost::MicroUsd(2500),
        }),
        Some(CostSource::Litellm),
    ))
    .await
    .unwrap();
    s.record(&call(
        "2026-12-08T10:00:00Z",
        Some(Usage {
            input_tokens: Some(4),
            output_tokens: None,
            cost: Cost::MicroUsd(1200),
        }),
        Some(CostSource::ProviderReported),
    ))
    .await
    .unwrap();
    s.record(&call(
        "2026-12-08T11:00:00Z",
        Some(Usage {
            input_tokens: Some(4),
            output_tokens: None,
            cost: Cost::Unknown,
        }),
        Some(CostSource::Unpriced),
    ))
    .await
    .unwrap();
    // A call that reached the provider but failed: no usage, so
    // `ok = false` — counted as a failed attempt, not as an unpriced response.
    s.record(&call(
        "2026-12-08T12:00:00Z",
        None,
        Some(CostSource::Unpriced),
    ))
    .await
    .unwrap();
    // Before the window: priced, but not counted.
    s.record(&call(
        "2026-11-15T09:00:00Z",
        Some(Usage {
            input_tokens: Some(10),
            output_tokens: None,
            cost: Cost::MicroUsd(9999),
        }),
        Some(CostSource::Manual),
    ))
    .await
    .unwrap();

    let spend = s.call_spend(ts("2026-12-01T00:00:00Z")).await.unwrap();
    assert_eq!(spend.micro_usd, 3700);
    assert_eq!(spend.unpriced, 1, "only the answered unpriced call");
    assert_eq!(spend.failed_unpriced, 1, "the failed attempt is separate");
}
