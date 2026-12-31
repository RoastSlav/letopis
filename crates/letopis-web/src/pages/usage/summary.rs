//! The usage page's data: the `?days=` window parser, the pure
//! [`summarize`] over the store's [`UsageRow`]s — the window's tiles, the
//! per-day numbers with the days without calls kept, and the per
//! role+provider+model table — and the [`cost_text`] rule: two decimals from
//! one cent up, four below it, integer arithmetic only (never `f64` for money).

use jiff::civil::Date;
use letopis_core::ports::UsageRow;

use crate::fmt;

/// The window sizes the page offers, as `?days=` values.
const WINDOWS: [u32; 3] = [7, 30, 90];

/// The window a missing or bad `?days=` falls back to — never an error.
const DEFAULT_DAYS: u32 = 30;

/// The `?days=` query value: one of [`WINDOWS`] when it parses to one, the
/// default [`DEFAULT_DAYS`] otherwise — "0", "1000", "x", "" or nothing.
#[must_use]
pub fn window_days(q: Option<&str>) -> u32 {
    match q.and_then(|text| text.parse::<u32>().ok()) {
        Some(days) if WINDOWS.contains(&days) => days,
        _ => DEFAULT_DAYS,
    }
}

/// One day of the window: the date and the window's sums that fell in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayUsage {
    /// The local day, in the zone the store read grouped by.
    pub date: Date,
    /// How many calls fell in the day.
    pub calls: u64,
    /// How many of them failed.
    pub failed: u64,
    /// The micro-USD the priced calls of the day cost.
    pub micro_usd: u64,
}

/// One role+provider+model of the window, summed over its days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelUsage {
    /// `Role::as_str` of the stored role.
    pub role: String,
    /// The provider's configured name.
    pub provider: String,
    /// The model id.
    pub model: String,
    /// How many calls were made.
    pub calls: u64,
    /// How many of them failed.
    pub failed: u64,
    /// The known input token counts summed.
    pub input_tokens: u64,
    /// The known output token counts summed.
    pub output_tokens: u64,
    /// The micro-USD of the priced calls.
    pub micro_usd: u64,
    /// How many calls a subscription covered.
    pub subscription_calls: u64,
    /// How many answered calls nothing could price.
    pub unpriced_calls: u64,
}

/// The window's whole picture: the tiles, one entry per day of the window
/// (the days without calls at zero) and the per role+provider+model table
/// sorted by role, provider and model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    /// How many calls the window holds.
    pub calls: u64,
    /// How many of them failed.
    pub failed: u64,
    /// The known input token counts summed.
    pub input_tokens: u64,
    /// The known output token counts summed.
    pub output_tokens: u64,
    /// The micro-USD of the priced calls.
    pub micro_usd: u64,
    /// How many calls a subscription covered.
    pub subscription_calls: u64,
    /// How many answered calls nothing could price.
    pub unpriced_calls: u64,
    /// One entry per day of `days`, in the order given.
    pub days: Vec<DayUsage>,
    /// One entry per role+provider+model the rows hold.
    pub models: Vec<ModelUsage>,
}

/// The whole window in one pass: every row lands in its day's entry (the days
/// without calls stay at zero) and in its role+provider+model's sum. A row
/// whose day is not one of `days` cannot happen — the window covers it — and
/// is skipped rather than counted twice.
#[must_use]
pub fn summarize(rows: &[UsageRow], days: &[Date]) -> Summary {
    let mut summary = Summary {
        days: days
            .iter()
            .map(|date| DayUsage {
                date: *date,
                calls: 0,
                failed: 0,
                micro_usd: 0,
            })
            .collect(),
        ..Summary::default()
    };
    for row in rows {
        let Some(day) = summary.days.iter_mut().find(|day| day.date == row.day) else {
            continue;
        };
        day.calls += row.calls;
        day.failed += row.failed;
        day.micro_usd = day.micro_usd.saturating_add(row.micro_usd);
        summary.calls += row.calls;
        summary.failed += row.failed;
        summary.input_tokens += row.input_tokens;
        summary.output_tokens += row.output_tokens;
        summary.micro_usd = summary.micro_usd.saturating_add(row.micro_usd);
        summary.subscription_calls += row.subscription_calls;
        summary.unpriced_calls += row.unpriced_calls;
        let held = summary.models.iter().any(|model| {
            model.role == row.role && model.provider == row.provider && model.model == row.model
        });
        if !held {
            summary.models.push(ModelUsage {
                role: row.role.clone(),
                provider: row.provider.clone(),
                model: row.model.clone(),
                calls: 0,
                failed: 0,
                input_tokens: 0,
                output_tokens: 0,
                micro_usd: 0,
                subscription_calls: 0,
                unpriced_calls: 0,
            });
        }
        if let Some(entry) = summary.models.iter_mut().find(|model| {
            model.role == row.role && model.provider == row.provider && model.model == row.model
        }) {
            entry.calls += row.calls;
            entry.failed += row.failed;
            entry.input_tokens += row.input_tokens;
            entry.output_tokens += row.output_tokens;
            entry.micro_usd = entry.micro_usd.saturating_add(row.micro_usd);
            entry.subscription_calls += row.subscription_calls;
            entry.unpriced_calls += row.unpriced_calls;
        }
    }
    summary
        .models
        .sort_by(|a, b| (&a.role, &a.provider, &a.model).cmp(&(&b.role, &b.provider, &b.model)));
    summary
}

/// The cost text: exactly zero reads `$0`, four decimals for
/// 1..9,999 micro-USD, two decimals (`fmt::usd`) from one cent (`10_000`
/// micro-USD) up — integer arithmetic only, rounded half up. The only place
/// the page's cost is formatted.
#[must_use]
pub fn cost_text(micro_usd: u64) -> String {
    if micro_usd == 0 {
        return "$0".to_string();
    }
    if micro_usd >= 10_000 {
        return crate::fmt::usd(micro_usd);
    }
    // Hundredths of a micro-cent: `(value + 50) / 100` rounds half up.
    let units = micro_usd.saturating_add(50) / 100;
    format!("${}.{:04}", units / 10_000, units % 10_000)
}

/// The guide's text for a cost chart: the guide in whole
/// micro-USD as "$0.005", "$1" or "$2,000" — the dollars through
/// [`fmt::thousands`] like every other sum on the page, the fraction
/// trailing-zero-trimmed, and never "0" for a small guide.
#[must_use]
pub fn guide_text(micro_usd: u64) -> String {
    let dollars = micro_usd / 1_000_000;
    let rest = micro_usd % 1_000_000;
    if rest == 0 {
        return format!("${}", fmt::thousands(dollars));
    }
    let padded = format!("{rest:06}");
    let fraction = padded.trim_end_matches('0');
    format!("${}.{}", fmt::thousands(dollars), fraction)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    /// One row of the store's read: `day`, the sums given, the rest zero.
    fn row(day: Date, calls: u64, failed: u64, micro_usd: u64) -> UsageRow {
        UsageRow {
            day,
            role: "quick_pass".to_string(),
            provider: "litellm".to_string(),
            model: "test-model".to_string(),
            calls,
            failed,
            input_tokens: 0,
            output_tokens: 0,
            micro_usd,
            subscription_calls: 0,
            unpriced_calls: 0,
        }
    }

    /// "7", "90" pass; "0", "1000", "x", "" and nothing all fall back
    /// to 30 — never an error.
    #[test]
    fn window_days_accepts_7_30_90_and_defaults_to_30() {
        assert_eq!(window_days(Some("7")), 7);
        assert_eq!(window_days(Some("30")), 30);
        assert_eq!(window_days(Some("90")), 90);
        assert_eq!(window_days(Some("0")), 30);
        assert_eq!(window_days(Some("1000")), 30);
        assert_eq!(window_days(Some("x")), 30);
        assert_eq!(window_days(Some("")), 30);
        assert_eq!(window_days(None), 30);
    }

    /// The days without calls are filled with zeros, in order.
    #[test]
    fn summarize_fills_days_without_calls_with_zero() {
        let days = [date(2026, 12, 6), date(2026, 12, 7), date(2026, 12, 8)];
        let rows = [row(days[1], 3, 1, 2_500)];
        let summary = summarize(&rows, &days);
        assert_eq!(summary.days.len(), 3);
        assert_eq!(
            summary.days[0],
            DayUsage {
                date: days[0],
                calls: 0,
                failed: 0,
                micro_usd: 0
            }
        );
        assert_eq!(summary.days[1].calls, 3);
        assert_eq!(summary.days[1].failed, 1);
        assert_eq!(summary.days[1].micro_usd, 2_500);
        assert_eq!(summary.days[2].calls, 0);
        assert_eq!(summary.calls, 3);
    }

    /// Rows of one role+provider+model on different days sum into one
    /// table row.
    #[test]
    fn summarize_sums_rows_per_role_and_model_across_days() {
        let days = [date(2026, 12, 7), date(2026, 12, 8)];
        let mut first = row(days[0], 2, 0, 1_000);
        first.input_tokens = 10;
        first.output_tokens = 4;
        let mut second = row(days[1], 3, 1, 2_000);
        second.input_tokens = 5;
        second.output_tokens = 2;
        second.provider = "codex".to_string();
        let summary = summarize(&[first, second], &days);
        assert_eq!(summary.models.len(), 2, "one row per provider");
        let litellm = summary
            .models
            .iter()
            .find(|model| model.provider == "litellm")
            .expect("the litellm row");
        assert_eq!(
            (litellm.calls, litellm.failed, litellm.micro_usd),
            (2, 0, 1_000)
        );
        assert_eq!((litellm.input_tokens, litellm.output_tokens), (10, 4));
        // The table is sorted by role, provider, model.
        assert_eq!(summary.models[0].provider, "codex");
        assert_eq!(summary.models[1].provider, "litellm");
    }

    /// Failed, subscription and unpriced stay separate — none folds
    /// into another's count, and the tiles carry all three.
    #[test]
    fn summarize_keeps_failed_subscription_and_unpriced_separate() {
        let day = date(2026, 12, 8);
        let mut priced = row(day, 4, 1, 3_000);
        priced.subscription_calls = 2;
        priced.unpriced_calls = 1;
        let summary = summarize(&[priced], &[day]);
        assert_eq!(summary.calls, 4);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.micro_usd, 3_000);
        assert_eq!(summary.subscription_calls, 2);
        assert_eq!(summary.unpriced_calls, 1);
        assert_eq!(summary.days[0].failed, 1);
        assert_eq!(summary.models[0].subscription_calls, 2);
        assert_eq!(summary.models[0].unpriced_calls, 1);
    }

    /// The guide's text reads through the page's own
    /// functions — "$0.005" for a guide under a dollar, "$1" for one dollar,
    /// "$2,000" for two thousand — and never "0" for a small guide.
    #[test]
    fn the_guide_text_reads_like_the_rest_of_the_page() {
        assert_eq!(guide_text(5_000), "$0.005");
        assert_eq!(guide_text(50_000), "$0.05");
        assert_eq!(guide_text(500_000), "$0.5");
        assert_eq!(guide_text(1_000_000), "$1");
        assert_eq!(guide_text(2_000_000_000), "$2,000");
    }

    /// Two decimals from one cent up, four below it, rounded half up.
    #[test]
    fn cost_text_uses_two_decimals_and_four_under_a_cent() {
        assert_eq!(cost_text(0), "$0");
        assert_eq!(cost_text(1), "$0.0000");
        assert_eq!(cost_text(1_234), "$0.0012");
        assert_eq!(cost_text(1_250), "$0.0013");
        assert_eq!(cost_text(9_999), "$0.0100");
        assert_eq!(cost_text(10_000), "$0.01");
        assert_eq!(cost_text(1_234_567), "$1.23");
        assert_eq!(cost_text(12_345_678), "$12.35");
    }
}
