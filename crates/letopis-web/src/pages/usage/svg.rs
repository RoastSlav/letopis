//! The usage page's bar charts: server-rendered SVG, no
//! JavaScript and no inline style. One `<svg>` per chart, `role="img"` with a
//! full sentence as its label — the highest day and the sum; every bar a
//! `<rect class="bar">`, the colour from the class in `app.css`, never a
//! `fill=` literal, carrying its label and value as text in its `<title>`.
//! The bars scale to the guide value — the smallest 1, 2 or 5 × 10^k strictly
//! above the highest — not to the maximum. Two horizontal guide lines stand
//! at 0 and the guide, their values as HTML text at the left; the first,
//! middle and last day below. Failed calls are a second segment in the bad
//! colour with a two-word legend — told by the word and the legend too, not
//! by colour alone. The same numbers stand in the visible day table, so the
//! chart is never the only carrier.

use maud::{Markup, html};

use crate::fmt;

/// One bar of a chart: its label and value as text, the value the height
/// scales by, and the second segment's value — the failed calls — `0` draws
/// no second segment. The values are whole units the chart's own: micro-USD
/// for cost, calls for counts — never floats, so the guide
/// stays exact for sums under a dollar.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    /// The bar's label — a day — as the `<title>`'s first half.
    pub label: String,
    /// The value the height scales against the guide, in whole units.
    pub value: u64,
    /// The value as text — the `<title>`'s second half.
    pub text: String,
    /// The second segment's value (failed calls); `0` draws none.
    pub failed: u64,
}

/// The chart's fixed height: the bars scale within the top 100, and the
/// baseline band closes the SVG.
const HEIGHT: usize = 104;

/// The bar area's baseline: the tallest bar reaches `y = 0`, the flat ones
/// sit here.
const BASELINE: f64 = 100.0;

/// The chart's fixed width: one size for every window, the
/// bars spread evenly inside it.
const VIEW_WIDTH: usize = 1000;

/// One bar chart: `title` and `sum` feed the `aria-label` sentence (the
/// highest day and the sum); `legend` stands the two-word legend for
/// the failed segment; `guide_text` names the guide beside its line through
/// the page's own functions (`summary::guide_text` for cost,
/// [`fmt::thousands`] for counts). Around the SVG a `<figure>`
/// with the plain-HTML caption (SVG text would shrink on a
/// phone): the highest day above the bars, the guide values as HTML text at
/// the left, the first, middle and last day under them. Every label
/// and text is escaped by maud.
#[must_use]
pub fn bar_chart(
    title: &str,
    sum: &str,
    bars: &[Bar],
    legend: bool,
    guide_text: fn(u64) -> String,
) -> Markup {
    let count = bars.len();
    let width = bar_width(count);
    let highest = bars.iter().map(|bar| bar.value).fold(0, u64::max);
    let guide = guide_value(highest);
    // The sum names the window's failed calls — "… 293 calls
    // in all, 25 of them failed" — even when the highest day had none;
    // nothing stands after "in all" when none failed.
    let failed_total: u64 = bars.iter().map(|bar| bar.failed).sum();
    let label = match highest_bar(bars) {
        Some(high) if failed_total > 0 => format!(
            "{title}, highest {} on {}, {sum} in all, {} of them failed",
            high.text,
            high.label,
            fmt::thousands(failed_total)
        ),
        Some(high) => format!(
            "{title}, highest {} on {}, {sum} in all",
            high.text, high.label
        ),
        None => title.to_string(),
    };
    let days = day_labels(bars);
    html! {
        figure class="chart-fig panel" {
            @if let Some(high) = highest_bar(bars) {
                figcaption { "Highest: " (high.text) " on " (high.label) }
            }
            div class="chart-plot" {
                div class="chart-scale" aria-hidden="true" {
                    span { (guide_text(guide)) }
                    span { "0" }
                }
                svg class="chart" viewBox=(format!("0 0 {VIEW_WIDTH} {HEIGHT}")) preserveAspectRatio="none" role="img" aria-label=(label) {
                    rect class="chart-guide" x="0" y="0" width=(VIEW_WIDTH) height="1" {}
                    @for (index, bar) in bars.iter().enumerate() {
                        // Both parts stand in one `<g>` with one
                        // `<title>`; when both exist each takes at least two
                        // units and the total grows with them, so a small day
                        // with failed calls never reads all failed.
                        @let failed_height = bar_height(bar.failed, guide);
                        @let ok_height = bar_height(bar.value.saturating_sub(bar.failed), guide);
                        @let height = if bar.failed > 0 {
                            ok_height + failed_height
                        } else {
                            bar_height(bar.value, guide)
                        };
                        g {
                            title { (bar.label) ": " (bar.text) }
                            rect class="bar" x=(coord(bar_x(index, count))) y=(BASELINE - height) width=(coord(width)) height=(height - failed_height) {}
                            @if failed_height > 0.0 {
                                rect class="bar-failed" x=(coord(bar_x(index, count))) y=(BASELINE - failed_height) width=(coord(width)) height=(failed_height) {}
                            }
                        }
                    }
                    rect class="chart-baseline" x="0" y=(BASELINE) width=(VIEW_WIDTH) height="4" {}
                }
            }
            @if legend {
                p class="chart-legend" {
                    span class="swatch swatch-failed" {}
                    span { "Failed" }
                    span class="swatch swatch-calls" {}
                    span { "Calls" }
                }
            }
            @if !days.is_empty() {
                p class="chart-days" {
                    @for day in &days {
                        span { (day) }
                    }
                }
            }
        }
    }
}

/// The guide value: the smallest of 1, 2 or 5 × 10^k strictly above the
/// highest, `k` whole — below zero too, so a cost chart of micro-USD finds
/// 5000 for 2500 and 50,000 for 30,000. Whole units only: the
/// guide is exact, and an all-zero set keeps its sentence, never a guide of
/// zero.
#[must_use]
pub fn guide_value(highest: u64) -> u64 {
    let mut power = 1u64;
    loop {
        for multiplier in [1u64, 2, 5] {
            if let Some(candidate) = multiplier.checked_mul(power)
                && candidate > highest
            {
                return candidate;
            }
        }
        power = match power.checked_mul(10) {
            Some(power) => power,
            // Past every candidate: the highest itself stands as the guide.
            None => return highest,
        };
    }
}

/// The bar's width for a set of `count` bars: 70% of the slot, capped so a
/// short window's bars stay slim.
fn bar_width(count: usize) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let slot = VIEW_WIDTH as f64 / count as f64;
    f64::min(slot * 0.7, 40.0)
}

/// The bar `index`'s x: its slot's middle minus half the width, so the bars
/// spread evenly and the last one ends inside the viewBox.
fn bar_x(index: usize, count: usize) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let slot = VIEW_WIDTH as f64 / count as f64;
    (index as f64 + 0.5) * slot - bar_width(count) / 2.0
}

/// A coordinate as text: two decimals, so the SVG carries no float noise.
fn coord(value: f64) -> String {
    format!("{value:.2}")
}

/// The highest bar: the largest value, the first bar winning a tie. `None` for an empty set.
fn highest_bar(bars: &[Bar]) -> Option<&Bar> {
    bars.iter()
        .reduce(|best, bar| if bar.value > best.value { bar } else { best })
}

/// The bar's height: `value / guide * 100`, two decimals — `0` for a
/// zero value, and at least `2` for any positive value (the chart draws at a fixed 8 rem, so the floor stays visible on a
/// phone), so a small number never disappears.
fn bar_height(value: u64, guide: u64) -> f64 {
    if guide == 0 || value == 0 {
        return 0.0;
    }
    let height = value as f64 / guide as f64 * 100.0;
    if height < 2.0 {
        return 2.0;
    }
    (height * 100.0).round() / 100.0
}

/// The days below the chart: the first, the middle and the last,
/// repeated days standing once.
fn day_labels(bars: &[Bar]) -> Vec<&str> {
    match bars.len() {
        0 => Vec::new(),
        1 => vec![bars[0].label.as_str()],
        count => {
            let mut days = vec![
                bars[0].label.as_str(),
                bars[count / 2].label.as_str(),
                bars[count - 1].label.as_str(),
            ];
            days.dedup();
            days
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One bar, no second segment.
    fn bar(label: &str, value: u64, text: &str) -> Bar {
        Bar {
            label: label.to_string(),
            value,
            text: text.to_string(),
            failed: 0,
        }
    }

    /// One bar with a failed segment.
    fn failed_bar(label: &str, value: u64, failed: u64, text: &str) -> Bar {
        Bar {
            label: label.to_string(),
            value,
            text: text.to_string(),
            failed,
        }
    }

    /// The heights scale to the guide — the smallest 1, 2 or
    /// 5 × 10^k above the highest — not to the maximum: the highest 4 scales
    /// to 5, so the bars stand at 20 and 80.
    #[test]
    fn bar_heights_scale_to_the_largest_value() {
        let bars = [bar("a", 1, "1"), bar("b", 4, "4")];
        let markup = bar_chart("cost", "$5", &bars, false, crate::fmt::thousands).into_string();
        assert!(markup.contains("height=\"20\""), "{markup}");
        assert!(markup.contains("height=\"80\""), "{markup}");
        assert_eq!(bar_height(0, 5), 0.0);
        assert_eq!(bar_height(1, 5), 20.0);
        assert_eq!(bar_height(4, 5), 80.0);
    }

    /// The guide values are round and above the highest — the
    /// smallest of 1, 2 or 5 × 10^k strictly above it, whole units and `k`
    /// below zero too: 2500 micro-USD scales to 5000, 30,000 to 50,000,
    /// 590,000 to 1,000,000 — never flat for sums under a dollar.
    #[test]
    fn the_guide_values_are_round_and_above_the_highest() {
        assert_eq!(guide_value(0), 1);
        assert_eq!(guide_value(1), 2);
        assert_eq!(guide_value(7), 10);
        assert_eq!(guide_value(90), 100);
        assert_eq!(guide_value(1234), 2000);
        assert_eq!(guide_value(2500), 5000);
        assert_eq!(guide_value(30_000), 50_000);
        assert_eq!(guide_value(590_000), 1_000_000);
    }

    /// Failed calls are their own segment in the bad colour,
    /// at the bottom of the bar — the exact `y` and `height` of both rects
    /// pin it (a failed part on top of the bar fails here); both stand in one
    /// `<g>` with one `<title>`; a small day with failed calls keeps both
    /// parts at two units and the total grows with them; an all-failed day
    /// draws the failed part alone; the legend names them in words.
    #[test]
    fn failed_calls_are_their_own_segment() {
        // 90 calls with 8 failed on a guide of 100: the failed part stands at
        // the bottom (y 92, height 8), the accent on top (y 10, height 82).
        let bars = [failed_bar("2026-12-05", 90, 8, "90 calls, 8 failed")];
        let markup = bar_chart(
            "Calls per day",
            "90 calls, 8 failed",
            &bars,
            true,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(
            markup.contains("<g><title>2026-12-05: 90 calls, 8 failed</title>"),
            "{markup}"
        );
        assert!(
            markup.contains(
                "<rect class=\"bar\" x=\"480.00\" y=\"10\" width=\"40.00\" height=\"82\"></rect>"
            ),
            "{markup}"
        );
        assert!(
            markup.contains("<rect class=\"bar-failed\" x=\"480.00\" y=\"92\" width=\"40.00\" height=\"8\"></rect>"),
            "{markup}"
        );
        assert_eq!(markup.matches("<title>").count(), 1, "{markup}");
        assert!(markup.contains(">Failed<"), "{markup}");
        assert!(markup.contains(">Calls</span>"), "{markup}");
        // A small day on a high guide: 3 calls with 1 failed — both parts at
        // two units, the total four.
        let bars = [
            failed_bar("2026-12-05", 100, 0, "100 calls"),
            failed_bar("2026-12-06", 3, 1, "3 calls, 1 failed"),
        ];
        let markup = bar_chart(
            "Calls per day",
            "103 calls, 1 failed",
            &bars,
            true,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(
            markup.contains(
                "<rect class=\"bar\" x=\"730.00\" y=\"96\" width=\"40.00\" height=\"2\"></rect>"
            ),
            "{markup}"
        );
        assert!(
            markup.contains("<rect class=\"bar-failed\" x=\"730.00\" y=\"98\" width=\"40.00\" height=\"2\"></rect>"),
            "{markup}"
        );
        // An all-failed day: the accent stands at zero, the failed part alone.
        let bars = [failed_bar("2026-12-07", 5, 5, "5 calls, 5 failed")];
        let markup = bar_chart(
            "Calls per day",
            "5 calls, 5 failed",
            &bars,
            true,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(
            markup.contains(
                "<rect class=\"bar\" x=\"480.00\" y=\"50\" width=\"40.00\" height=\"0\"></rect>"
            ),
            "{markup}"
        );
        assert!(
            markup.contains("<rect class=\"bar-failed\" x=\"480.00\" y=\"50\" width=\"40.00\" height=\"50\"></rect>"),
            "{markup}"
        );
    }

    /// The label names the window's failed calls through the
    /// sum — "… highest 90 calls on 2026-12-05, 93 calls in all, 1 of them
    /// failed" — even when the highest day had none; nothing stands after
    /// "in all" when none failed.
    #[test]
    fn the_label_names_the_failed_calls_of_the_window() {
        let bars = [
            failed_bar("2026-12-05", 90, 0, "90 calls"),
            failed_bar("2026-12-06", 3, 1, "3 calls, 1 failed"),
        ];
        let markup = bar_chart(
            "Calls per day",
            "93 calls",
            &bars,
            true,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(
            markup.contains("aria-label=\"Calls per day, highest 90 calls on 2026-12-05, 93 calls in all, 1 of them failed\""),
            "{markup}"
        );
        // No failure at all: nothing after "in all".
        let bars = [failed_bar("2026-12-05", 90, 0, "90 calls")];
        let markup = bar_chart(
            "Calls per day",
            "90 calls",
            &bars,
            true,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(
            markup.contains(
                "aria-label=\"Calls per day, highest 90 calls on 2026-12-05, 90 calls in all\""
            ),
            "{markup}"
        );
        assert!(!markup.contains("of them failed"), "{markup}");
    }

    /// An all-zero set draws zero-height bars — nothing invented.
    #[test]
    fn an_all_zero_series_draws_zero_height_bars() {
        let bars = [bar("a", 0, "0"), bar("b", 0, "0")];
        let markup = bar_chart("cost", "$0", &bars, false, crate::fmt::thousands).into_string();
        assert_eq!(markup.matches("height=\"0\"").count(), 2, "{markup}");
        assert_eq!(bar_height(0, 1), 0.0);
    }

    /// A positive value too small to draw stays two
    /// units high, so it stays visible at the chart's fixed 8 rem height.
    #[test]
    fn a_small_positive_value_is_at_least_two_units_high() {
        assert_eq!(bar_height(1, 1000), 2.0);
        let bars = [bar("a", 1, "x"), bar("b", 1000, "y")];
        let markup = bar_chart("cost", "$1000", &bars, false, crate::fmt::thousands).into_string();
        assert!(markup.contains("height=\"2\""), "{markup}");
    }

    /// Every bar carries its label and text as a `<title>`.
    #[test]
    fn every_bar_has_a_title_with_label_and_text() {
        let bars = [bar("2026-12-08", 2, "$0.02"), bar("2026-12-07", 1, "$0.01")];
        let markup =
            bar_chart("Cost per day", "$0.03", &bars, false, crate::fmt::thousands).into_string();
        assert!(
            markup.contains("<title>2026-12-08: $0.02</title>"),
            "{markup}"
        );
        assert!(
            markup.contains("<title>2026-12-07: $0.01</title>"),
            "{markup}"
        );
        assert_eq!(markup.matches("<rect class=\"bar\"").count(), 2, "{markup}");
    }

    /// Labels and texts are third-party text: escaped, never markup.
    #[test]
    fn labels_and_text_are_escaped() {
        let bars = [bar("<script>x</script>", 1, "a\"b<c>")];
        let markup = bar_chart("t", "1", &bars, false, crate::fmt::thousands).into_string();
        assert!(
            markup.contains("&lt;script&gt;x&lt;/script&gt;: a&quot;b&lt;c&gt;"),
            "{markup}"
        );
        assert!(!markup.contains("<script"), "{markup}");
    }

    /// The `<svg>` is an image whose label is a full
    /// sentence — what it shows, the highest day and the sum — and
    /// stretches to its fixed CSS box (no text stands inside it).
    #[test]
    fn the_svg_has_role_img_and_an_aria_label() {
        let markup = bar_chart(
            "Cost per day, 7 days",
            "$1",
            &[bar("a", 1, "1")],
            false,
            crate::fmt::thousands,
        )
        .into_string();
        assert!(markup.contains("role=\"img\""), "{markup}");
        assert!(
            markup.contains("aria-label=\"Cost per day, 7 days, highest 1 on a, $1 in all\""),
            "{markup}"
        );
        assert!(markup.contains("preserveAspectRatio=\"none\""), "{markup}");
    }

    /// No inline style, no script, no event attribute — the CSP's
    /// `default-src 'self'` stays unbroken.
    #[test]
    fn no_style_attribute_and_no_script() {
        let markup =
            bar_chart("t", "1", &[bar("a", 1, "1")], false, crate::fmt::thousands).into_string();
        assert!(!markup.contains("style="), "{markup}");
        assert!(!markup.contains("<script"), "{markup}");
        assert!(!markup.contains("onload"), "{markup}");
    }

    /// One chart size for every window — the viewBox is fixed and the
    /// bars spread evenly inside it, so 7, 30 and 90 days draw the same
    /// height.
    #[test]
    fn the_chart_has_one_size_for_every_window() {
        for count in [7, 30, 90] {
            let bars: Vec<Bar> = (0..count)
                .map(|index| bar(&format!("d{index}"), 1, "1"))
                .collect();
            let markup = bar_chart("t", "1", &bars, false, crate::fmt::thousands).into_string();
            assert!(
                markup.contains("viewBox=\"0 0 1000 104\""),
                "{count}: {markup}"
            );
        }
    }

    /// The bars stay visible — every width is positive and the last
    /// bar ends inside the viewBox, at every window size.
    #[test]
    fn the_last_bar_ends_inside_the_viewbox() {
        for count in [1, 7, 30, 90] {
            let width = bar_width(count);
            assert!(width > 0.0, "{count}: {width}");
            let last_end = bar_x(count - 1, count) + width;
            assert!(last_end <= 1000.0, "{count}: {last_end}");
        }
    }

    /// The caption names the highest day in words; the first day wins
    /// a tie.
    #[test]
    fn the_highest_day_is_named_first_wins_a_tie() {
        let bars = [
            bar("2026-12-05", 590_000, "$0.59"),
            bar("2026-12-06", 300_000, "$0.30"),
        ];
        let markup =
            bar_chart("Cost per day", "$0.89", &bars, false, crate::fmt::thousands).into_string();
        assert!(
            markup.contains("<figcaption>Highest: $0.59 on 2026-12-05</figcaption>"),
            "{markup}"
        );
        let tied = [bar("a", 1, "1"), bar("b", 1, "1")];
        let markup = bar_chart("t", "2", &tied, false, crate::fmt::thousands).into_string();
        assert!(markup.contains("Highest: 1 on a"), "{markup}");
        assert!(!markup.contains("Highest: 1 on b"), "{markup}");
    }

    /// The figure frames the SVG — the first, middle and last day
    /// under the bars, in plain HTML, never SVG text; the guide
    /// values stand as HTML text at the left; the thin baseline closes the
    /// bars.
    #[test]
    fn the_first_middle_and_last_day_frame_the_chart() {
        let bars = [
            bar("2026-12-01", 1, "1"),
            bar("2026-12-02", 2, "2"),
            bar("2026-12-03", 3, "3"),
        ];
        let markup = bar_chart("t", "6", &bars, false, crate::fmt::thousands).into_string();
        assert!(
            markup.contains("<figure class=\"chart-fig panel\">"),
            "{markup}"
        );
        assert!(markup.contains("<figcaption>"), "{markup}");
        assert!(
            markup.contains(
                "<p class=\"chart-days\"><span>2026-12-01</span><span>2026-12-02</span><span>2026-12-03</span></p>"
            ),
            "{markup}"
        );
        assert!(
            markup.contains(
                "<div class=\"chart-scale\" aria-hidden=\"true\"><span>5</span><span>0</span></div>"
            ),
            "{markup}"
        );
        assert!(!markup.contains("<text"), "{markup}");
        assert!(
            markup.contains("<rect class=\"chart-baseline\""),
            "{markup}"
        );
        assert!(markup.contains("<rect class=\"chart-guide\""), "{markup}");
    }
}
