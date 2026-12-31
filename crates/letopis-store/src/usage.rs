//! The per-day read of the `model_calls` table: one grouped row per local day, role,
//! provider and model ([`UsageRow`]). It sits next to the trait impl in `simple.rs`
//! because that file is at the R7 limit; the impl there is a call into this module.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::error::StoreError;
use letopis_core::ports::UsageRow;
use sqlx::PgPool;

use crate::error::{backend, db};
use crate::simple::clamp_sum;
use crate::time::to_db;

/// One grouped row as the database sends it. The counts are `BIGINT`; every sum
/// travels as `NUMERIC` text and is clamped in Rust, never cast to `BIGINT` in SQL
/// (a sum past i64 clamps to the top, the same rule as `call_spend`).
#[derive(sqlx::FromRow)]
struct UsageDbRow {
    day: String,
    role: String,
    provider: String,
    model: String,
    calls: i64,
    failed: i64,
    input_tokens: String,
    output_tokens: String,
    micro_usd: String,
    subscription_calls: i64,
    unpriced_calls: i64,
}

/// The groups in `[since, until)`: the day the calls fall in, in the zone `tz` names.
/// A zone with no IANA name (`TimeZone::fixed(..)`) groups as UTC, the same rule the
/// memory store follows. Sorted by day descending, then role, provider and model in
/// the database's byte collation.
pub(crate) async fn usage_rows(
    pool: &PgPool,
    since: Timestamp,
    until: Timestamp,
    tz: &TimeZone,
) -> Result<Vec<UsageRow>, StoreError> {
    let zone = tz.iana_name().unwrap_or("UTC");
    let rows: Vec<UsageDbRow> = sqlx::query_as(
        "SELECT ((at AT TIME ZONE $3)::date)::TEXT AS day, role, provider, model,
                COUNT(*) AS calls,
                COUNT(*) FILTER (WHERE NOT ok) AS failed,
                COALESCE(SUM(input_tokens), 0)::TEXT AS input_tokens,
                COALESCE(SUM(output_tokens), 0)::TEXT AS output_tokens,
                COALESCE(SUM(cost_micro_usd) FILTER (WHERE cost_kind = 'micro_usd'), 0)::TEXT
                    AS micro_usd,
                COUNT(*) FILTER (WHERE cost_kind = 'subscription') AS subscription_calls,
                COUNT(*) FILTER (WHERE cost_source = 'unpriced' AND ok) AS unpriced_calls
         FROM model_calls
         WHERE at >= $1 AND at < $2
         GROUP BY 1, 2, 3, 4
         ORDER BY 1 DESC, role COLLATE \"C\", provider COLLATE \"C\", model COLLATE \"C\"",
    )
    .bind(to_db(since))
    .bind(to_db(until))
    .bind(zone)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    rows.iter().map(into_usage_row).collect()
}

/// One database row as the port's row: the day text is an ISO date, the sums clamp.
/// A day that is not a date is a store fault, so it is an error and not a silent
/// default date.
fn into_usage_row(row: &UsageDbRow) -> Result<UsageRow, StoreError> {
    Ok(UsageRow {
        day: row.day.parse().map_err(backend)?,
        role: row.role.clone(),
        provider: row.provider.clone(),
        model: row.model.clone(),
        calls: count(row.calls),
        failed: count(row.failed),
        input_tokens: clamp_sum(&row.input_tokens),
        output_tokens: clamp_sum(&row.output_tokens),
        micro_usd: clamp_sum(&row.micro_usd),
        subscription_calls: count(row.subscription_calls),
        unpriced_calls: count(row.unpriced_calls),
    })
}

/// A `BIGINT` count as a `u64`: a negative count would be the database's fault, so it
/// reads as 0.
fn count(n: i64) -> u64 {
    u64::try_from(n.max(0)).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use super::*;

    /// One row as the database sends it, with the day set to `day`.
    fn row_with_day(day: &str) -> UsageDbRow {
        UsageDbRow {
            day: day.to_string(),
            role: "check".to_string(),
            provider: "test".to_string(),
            model: "test-model".to_string(),
            calls: 1,
            failed: 0,
            input_tokens: "0".to_string(),
            output_tokens: "0".to_string(),
            micro_usd: "0".to_string(),
            subscription_calls: 0,
            unpriced_calls: 0,
        }
    }

    /// A day that is not an ISO date is an error, never a default date the page would
    /// show as a real day.
    #[test]
    fn a_day_that_is_not_a_date_is_an_error() {
        for day in ["yesterday", "2026-13-40", ""] {
            assert!(
                into_usage_row(&row_with_day(day)).is_err(),
                "{day:?} is not a date"
            );
        }
        let row = into_usage_row(&row_with_day("2026-12-09")).unwrap();
        assert_eq!(row.day.to_string(), "2026-12-09");
        assert_eq!(row.calls, 1);
    }
}
