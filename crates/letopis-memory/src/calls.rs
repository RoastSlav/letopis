//! Model-call recording and spend stats, in memory.

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use letopis_core::error::StoreError;
use letopis_core::model::{Cost, ModelCall};
use letopis_core::ports::{CallSpend, ModelCallLog, ModelCallStats, UsageRow};
use letopis_core::pricing::CostSource;
use std::cmp::Ordering;
use std::collections::BTreeMap;

use super::MemoryStore;

/// The zone a call's local day is taken in: a zone with no IANA name
/// (`TimeZone::fixed(..)`) groups as UTC, the same rule the Postgres store follows
/// with its `"UTC"` fallback.
fn day_zone(tz: &TimeZone) -> TimeZone {
    match tz.iana_name() {
        Some(_) => tz.clone(),
        None => TimeZone::UTC,
    }
}

/// Newest day first, then role, provider and model by bytes — the order the Postgres
/// query gives with `COLLATE "C"`.
fn by_day_then_names(a: &UsageRow, b: &UsageRow) -> Ordering {
    b.day
        .cmp(&a.day)
        .then_with(|| a.role.cmp(&b.role))
        .then_with(|| a.provider.cmp(&b.provider))
        .then_with(|| a.model.cmp(&b.model))
}

#[async_trait]
impl ModelCallLog for MemoryStore {
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError> {
        let mut state = self.lock();
        // The same id twice is the router's retry after an ambiguous failure; the
        // row is already there, so it is not counted twice (the Postgres store
        // does the same with `ON CONFLICT (id) DO NOTHING`).
        if !state
            .model_calls
            .iter()
            .any(|existing| existing.id == call.id)
        {
            state.model_calls.push(call.clone());
        }
        Ok(())
    }
}

#[async_trait]
impl ModelCallStats for MemoryStore {
    /// The same shape as the Postgres store: priced rows sum their micro-USD, and
    /// the unpriced counts split by whether the call answered —
    /// only answered ones make the month unmeasurable; failed attempts are shown
    /// separately.
    async fn call_spend(&self, since: Timestamp) -> Result<CallSpend, StoreError> {
        let state = self.lock();
        let mut micro_usd = 0u64;
        let mut unpriced = 0u64;
        let mut failed_unpriced = 0u64;
        for call in state.model_calls.iter().filter(|call| call.at >= since) {
            if let Some(usage) = &call.usage
                && let Cost::MicroUsd(micro) = usage.cost
            {
                micro_usd = micro_usd.saturating_add(micro);
            }
            if call.cost_source == Some(CostSource::Unpriced) {
                if call.ok {
                    unpriced += 1;
                } else {
                    failed_unpriced += 1;
                }
            }
        }
        Ok(CallSpend {
            micro_usd,
            unpriced,
            failed_unpriced,
        })
    }
    /// The groups in the half-open window `[since, until)`: one row per local day,
    /// role, provider and model, newest day first. The sums add up the known token
    /// counts and the priced micro-USD; a `Subscription` call counts as a
    /// subscription, an answered `Unpriced` one as unpriced.
    async fn usage(
        &self,
        since: Timestamp,
        until: Timestamp,
        tz: &TimeZone,
    ) -> Result<Vec<UsageRow>, StoreError> {
        let zone = day_zone(tz);
        let state = self.lock();
        let mut groups: BTreeMap<(Date, String, String, String), UsageRow> = BTreeMap::new();
        for call in state
            .model_calls
            .iter()
            .filter(|call| call.at >= since && call.at < until)
        {
            let day = call.at.to_zoned_datetime(zone.clone()).date();
            let row = groups
                .entry((
                    day,
                    call.role.as_str().to_string(),
                    call.provider.clone(),
                    call.model.clone(),
                ))
                .or_insert_with(|| UsageRow {
                    day,
                    role: call.role.as_str().to_string(),
                    provider: call.provider.clone(),
                    model: call.model.clone(),
                    calls: 0,
                    failed: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    micro_usd: 0,
                    subscription_calls: 0,
                    unpriced_calls: 0,
                });
            row.calls += 1;
            if !call.ok {
                row.failed += 1;
            }
            if let Some(usage) = &call.usage {
                row.input_tokens += u64::from(usage.input_tokens.unwrap_or(0));
                row.output_tokens += u64::from(usage.output_tokens.unwrap_or(0));
                match usage.cost {
                    Cost::MicroUsd(micro) => row.micro_usd = row.micro_usd.saturating_add(micro),
                    Cost::Subscription => row.subscription_calls += 1,
                    Cost::Free | Cost::Unknown => {}
                }
            }
            if call.ok && call.cost_source == Some(CostSource::Unpriced) {
                row.unpriced_calls += 1;
            }
        }
        let mut rows: Vec<UsageRow> = groups.into_values().collect();
        rows.sort_by(by_day_then_names);
        Ok(rows)
    }
}
