//! The usage page's month part: "This month" — the spend so far
//! against the soft budget, drawn as one SVG bar with a mark at the budget:
//! up to the budget in accent, the part above in bad colour, the words
//! "$0.12 over the budget" when the spend is past it and "Close to the
//! budget" from 80 %. A failing budget read: the sum alone and "Could not
//! read the budget.", no bar. The unpriced line shows in every case: "N
//! calls have no known price, so the real sum is higher." with "Which ones"
//! to the model table.

use letopis_core::ports::AdminError;
use letopis_core::ports::CallSpend;
use maud::{Markup, html};

use super::summary;
use crate::fmt;
use crate::message::{Kind, Message};

/// The part's heading: "This month".
const HEADING: &str = "This month";

/// The budget read's failure sentence — the part's own line, never a 500.
const READ_FAILED: &str = "Could not read the budget.";

/// The bar's label opens as a sentence: "Spent this month:
/// $0.92 of $0.80, $0.12 over the budget."
const LABEL_OPEN: &str = "Spent this month: ";

/// The near threshold: at least 80 % and at most 100 % of the budget is
/// close; above 100 % is over. 80 % = 4/5, in
/// integer arithmetic so the edges are exact.
const NEAR_PARTS: u128 = 4;
const NEAR_WHOLE: u128 = 5;

/// "This month": the spend against the budget in force, one SVG bar with the
/// mark at the budget, the state's words and the unpriced line. A failing
/// read: the sum alone and the part's line. The budget is always above 0, so
/// "no budget" is only a failed read.
pub(super) fn section(budget: &Result<f64, AdminError>, spend: &CallSpend) -> Markup {
    match budget {
        Ok(monthly) => with_bar(*monthly, spend),
        Err(error) => {
            tracing::warn!(error = %error, "web: usage: monthly budget read failed");
            html! {
                section {
                    h2 { (HEADING) }
                    div class="panel" {
                        p class="month-sum" { (fmt::usd(spend.micro_usd)) }
                        (Message::new(Kind::Error, html! { (READ_FAILED) }).render())
                        (unpriced_line(spend))
                    }
                }
            }
        }
    }
}

/// The bar with a budget in force: the large sum, the SVG bar, the state's
/// words and the unpriced line. The budget rounds to micro-USD before the
/// cast, and the near check stays integer — a
/// spend of exactly 80 % or 100 % reads close, never over.
fn with_bar(monthly: f64, spend: &CallSpend) -> Markup {
    let budget_micro = (monthly * 1_000_000.0).round() as u64;
    let spend_micro = spend.micro_usd;
    let over = spend_micro
        .checked_sub(budget_micro)
        .filter(|over| *over > 0);
    let near = spend_micro as u128 * NEAR_WHOLE >= budget_micro as u128 * NEAR_PARTS
        && spend_micro <= budget_micro;
    let head = format!("{} of {}", fmt::usd(spend_micro), fmt::usd(budget_micro));
    let state = match over {
        Some(over) => format!("{} over the budget", summary::cost_text(over)),
        None if near => "Close to the budget".to_string(),
        None => String::new(),
    };
    let (fill, over_width, mark) = geometry(spend_micro, budget_micro);
    let label = match state.is_empty() {
        true => format!("{LABEL_OPEN}{head}."),
        false => format!("{LABEL_OPEN}{head}, {}.", state.to_lowercase()),
    };
    html! {
        section {
            h2 { (HEADING) }
            div class="panel" {
                p class="month-sum" { (head) }
                svg class="budget-chart" viewBox="0 0 100 6" preserveAspectRatio="none" role="img" aria-label=(label) {
                    rect class="budget-track" x="0" y="0" width="100" height="6" {}
                    rect class="budget-fill" x="0" y="0" width=(coord(fill)) height="6" {}
                    @if let Some(width) = over_width {
                        rect class="budget-over" x=(coord(fill)) y="0" width=(coord(width)) height="6" {}
                    }
                    rect class="budget-mark" x=(coord(mark_x(mark))) y="0" width="1" height="6" {}
                }
                @if let Some(_) = over {
                    p class="month-over" { (state) }
                }
                @if near {
                    p class="month-near" { (state) }
                }
                (unpriced_line(spend))
            }
        }
    }
}

/// The bar's geometry: the scale is the larger of the spend and the budget,
/// the accent fills up to the smaller, the over part fills the rest, and the
/// mark stands at the budget's own place — `budget / scale`, kept inside the
/// bar: under the budget that is the bar's end, over it the
/// accent's end. The fill, the over part's width and the mark's x, in viewBox
/// units.
fn geometry(spend_micro: u64, budget_micro: u64) -> (f64, Option<f64>, f64) {
    let scale = f64::max(spend_micro as f64, budget_micro as f64);
    let fill = f64::min(spend_micro as f64, budget_micro as f64) / scale * 100.0;
    let over = (spend_micro > budget_micro).then_some(100.0 - fill);
    let mark = f64::min(budget_micro as f64 / scale * 100.0, 100.0);
    (fill, over, mark)
}

/// The mark's x: half a unit left of the budget's place — and never past 99,
/// so the whole rect stays inside the bar: at or under
/// the budget the mark stands at 99, the bar's last unit; never below 0
/// either: a budget far under the spend keeps the rect on the bar.
fn mark_x(mark: f64) -> f64 {
    (mark - 0.5).clamp(0.0, 99.0)
}

/// The unpriced line: "N calls have no known price, so the real sum is
/// higher." with "Which ones" to the model table — the count is the month's,
/// the table shows the chosen window.
fn unpriced_line(spend: &CallSpend) -> Markup {
    if spend.unpriced == 0 {
        return Markup::default();
    }
    html! {
        p {
            (fmt::thousands(spend.unpriced)) " "
            (fmt::plural(
                spend.unpriced,
                "call has no known price",
                "calls have no known price"
            ))
            ", so the real sum is higher. "
            a href="/usage?days=90#models" { "Which ones" }
        }
    }
}

/// A coordinate as text: two decimals, so the SVG carries no float noise.
fn coord(value: f64) -> String {
    format!("{value:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bar's geometry: the scale is the larger of the two sums — the
    /// accent fills up to the smaller, the over part the rest — and the mark
    /// stands at the budget's own place, `budget / scale`, inside the bar: under the budget and at zero spend the mark stands at
    /// the bar's end, over it at the accent's end.
    #[test]
    fn the_bar_fills_to_the_smaller_and_marks_the_budget() {
        // Under: the accent stops at the spend's share, the mark at the end.
        let (fill, over, mark) = geometry(79, 100);
        assert_eq!(fill, 79.0);
        assert_eq!(over, None);
        assert_eq!(mark, 100.0);
        // At the budget: the accent fills the bar, the mark at its end.
        let (fill, over, mark) = geometry(100, 100);
        assert_eq!(fill, 100.0);
        assert_eq!(over, None);
        assert_eq!(mark, 100.0);
        // Over: the accent fills to the budget's share, the over part the
        // rest, the mark at the accent's end.
        let (fill, over, mark) = geometry(125, 100);
        assert_eq!(fill, 80.0);
        assert_eq!(over, Some(20.0));
        assert_eq!(mark, 80.0);
        // Zero spend: an empty bar, the mark still at the budget — the end.
        let (fill, over, mark) = geometry(0, 100);
        assert_eq!(fill, 0.0);
        assert_eq!(over, None);
        assert_eq!(mark, 100.0);
        // the mark's rect stays inside the bar — at or under
        // the budget its x stands at 99, over it half a unit left of the
        // budget's place;: and never below 0 — a tiny budget's mark
        // stands at the bar's start, not left of it.
        assert_eq!(mark_x(100.0), 99.0);
        assert_eq!(mark_x(99.6016), 99.0);
        assert_eq!(mark_x(80.0), 79.5);
        assert_eq!(mark_x(0.4), 0.0);
        assert_eq!(mark_x(0.0), 0.0);
    }
}
