//! The usage page's window part: the window's tiles, the two per-day
//! charts — cost and calls, each with its two guide lines and the first,
//! middle and last day below — and the per-day table in its closed
//! `<details>`, the full text version of the charts. A window without calls:
//! the one sentence that says so in words.

use maud::{Markup, html};

use super::summary;
use super::svg;
use crate::fmt;
use crate::list::{Col, Role, list};

/// Parts 1, 3 and 4: the window's tiles and the two per-day charts — or, a
/// window without calls, the one sentence that says so in words. The month
/// stands above, the charts carry their full text version in
/// the closed day table below them, the model list after.
pub(super) fn period(usage: &summary::Summary) -> Markup {
    if usage.calls == 0 {
        return html! {
            section {
                h2 { "This period" }
                p { "No model calls in this period." }
            }
        };
    }
    let cost_bars: Vec<svg::Bar> = usage
        .days
        .iter()
        .map(|day| svg::Bar {
            label: day.date.strftime("%Y-%m-%d").to_string(),
            value: day.micro_usd,
            text: summary::cost_text(day.micro_usd),
            failed: 0,
        })
        .collect();
    let call_bars: Vec<svg::Bar> = usage
        .days
        .iter()
        .map(|day| svg::Bar {
            label: day.date.strftime("%Y-%m-%d").to_string(),
            value: day.calls,
            // One number, one look — the same thousands
            // separators as the tiles and tables, and the failed count in the
            // words beside it.
            text: if day.failed > 0 {
                format!(
                    "{} {}, {} failed",
                    fmt::thousands(day.calls),
                    fmt::plural(day.calls, "call", "calls"),
                    fmt::thousands(day.failed)
                )
            } else {
                format!(
                    "{} {}",
                    fmt::thousands(day.calls),
                    fmt::plural(day.calls, "call", "calls")
                )
            },
            failed: day.failed,
        })
        .collect();
    let title_days = usage.days.len();
    // An all-zero cost chart says so in words instead of drawing an
    // empty SVG (keeps today's sentence).
    let cost_chart = if usage.micro_usd == 0 {
        html! {
            p { "No cost in this period." }
        }
    } else {
        svg::bar_chart(
            &format!("Cost per day, {title_days} days"),
            &summary::cost_text(usage.micro_usd),
            &cost_bars,
            false,
            summary::guide_text,
        )
    };
    let calls_chart = svg::bar_chart(
        &format!("Calls per day, {title_days} days"),
        &format!(
            "{} {}",
            fmt::thousands(usage.calls),
            fmt::plural(usage.calls, "call", "calls")
        ),
        &call_bars,
        true,
        fmt::thousands,
    );
    html! {
        (tiles(usage))
        section {
            h2 { "Cost per day" }
            (cost_chart)
        }
        section {
            h2 { "Calls per day" }
            (calls_chart)
        }
        (day_table(usage))
    }
}

/// Part 1: the window's tiles — calls (with the failed count as its
/// second line), tokens (the total, the in/out split below), cost and
/// subscription calls: four, each number first and tabular; a zero one is
/// left out. The count nouns read singular at one ([`fmt::plural`]).
fn tiles(usage: &summary::Summary) -> Markup {
    let tokens = usage.input_tokens + usage.output_tokens;
    html! {
        section {
            h2 { "This period" }
            ul class="tiles" {
                li {
                    span class="tile-num" { (fmt::thousands(usage.calls)) }
                    " " (fmt::plural(usage.calls, "call", "calls"))
                    @if usage.failed > 0 {
                        span class="tile-sub" { (fmt::thousands(usage.failed)) " failed" }
                    }
                }
                @if tokens > 0 {
                    li {
                        span class="tile-num" { (fmt::thousands(tokens)) }
                        " tokens"
                        span class="tile-sub" {
                            (fmt::thousands(usage.input_tokens)) " in / "
                            (fmt::thousands(usage.output_tokens)) " out"
                        }
                    }
                }
                @if usage.micro_usd > 0 {
                    li {
                        span class="tile-num" { (summary::cost_text(usage.micro_usd)) }
                        " cost"
                    }
                }
                @if usage.subscription_calls > 0 {
                    li {
                        span class="tile-num" { (fmt::thousands(usage.subscription_calls)) }
                        " " (fmt::plural(
                            usage.subscription_calls,
                            "subscription call",
                            "subscription calls"
                        ))
                    }
                }
            }
        }
    }
}

/// Part 6: the per-day numbers as a table (through the one list
/// component) — date, calls, failed, cost — newest day first (the charts stay oldest → newest), in a closed `<details>`: the charts'
/// full text version. The number columns read with thousands
/// separators. Nothing for a window without calls.
fn day_table(usage: &summary::Summary) -> Markup {
    if usage.calls == 0 {
        return Markup::default();
    }
    let cols = [
        Col::new("Date", Role::Date),
        Col::new("Calls", Role::Num),
        Col::new("Failed", Role::Num),
        Col::new("Cost", Role::Num),
    ];
    let rows: Vec<Vec<Markup>> = usage
        .days
        .iter()
        .rev()
        .map(|day| {
            vec![
                html! { (day.date.strftime("%Y-%m-%d").to_string()) },
                html! { (fmt::thousands(day.calls)) },
                html! { (fmt::thousands(day.failed)) },
                html! { (summary::cost_text(day.micro_usd)) },
            ]
        })
        .collect();
    html! {
        details class="day-details" {
            summary { "Per day" }
            (list("Per day", &cols, rows))
        }
    }
}
