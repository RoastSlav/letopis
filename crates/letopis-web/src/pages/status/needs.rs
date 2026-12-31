//! The "Needs you" section: one row per cause, in order — the inbox,
//! the messages never processed, the jobs failed in the last 24 h, the AI
//! services not answering, the spend over the budget, a plugin whose program
//! changed. Each row is
//! one sentence with the number first and its link at the row's right end; a
//! failed read stands as one "Could not read this." row, and "Nothing needs
//! you." shows only when every read succeeded and nothing waits.

use letopis_core::admin::{PluginApprovalState, PluginView};
use letopis_core::ports::AdminError;
use letopis_core::status::StatusView;
use letopis_engine::error::EngineError;
use maud::{Markup, html};

use crate::fmt;

/// One "Needs you" row: one sentence — the number first — with its link at the
/// row's right end.
struct NeedRow {
    text: Markup,
    link: Option<(&'static str, &'static str)>,
}

/// The row a failed read stands as: "Could not read this." where it is used —
/// the cause never reaches the page.
fn unreadable() -> NeedRow {
    NeedRow {
        text: html! { "Could not read this." },
        link: None,
    }
}

/// The section: the causes of the five reads, in the order above, as a plain
/// list — one class, the row at least the tap floor tall (pages.css, `ul.needs`).
pub(super) fn needs_you(
    status: &Result<StatusView, AdminError>,
    inbox: &Result<u32, EngineError>,
    plugins: &Result<Vec<PluginView>, AdminError>,
    budget: &Result<f64, AdminError>,
) -> Markup {
    let mut rows: Vec<NeedRow> = Vec::new();
    match inbox {
        Ok(count) if *count > 0 => rows.push(NeedRow {
            text: html! {
                (count) " "
                (fmt::plural(u64::from(*count), "thing waits", "things wait"))
                " in the inbox"
            },
            link: Some(("Open the inbox", "/inbox")),
        }),
        Ok(_) => {}
        Err(_) => rows.push(unreadable()),
    }
    match status {
        Ok(view) => {
            if view.unprocessed > 0 {
                rows.push(NeedRow {
                    text: html! {
                        (view.unprocessed) " saved "
                        (fmt::plural(
                            u64::from(view.unprocessed),
                            "message was",
                            "messages were"
                        ))
                        " never processed"
                    },
                    link: Some(("See them", "/captures/unprocessed")),
                });
            }
            let failed = view.jobs.total(|c| c.failed);
            let shown = if failed > 0 {
                failed
            } else {
                view.jobs.failed.len() as u32
            };
            if shown > 0 {
                rows.push(NeedRow {
                    text: html! {
                        (shown) " " (fmt::plural(u64::from(shown), "job", "jobs"))
                        " failed in the last 24 hours"
                    },
                    link: Some(("See the jobs", "/#jobs")),
                });
            }
            let down = view.providers.iter().filter(|p| !p.up).count() as u64;
            if down > 0 {
                rows.push(NeedRow {
                    text: html! {
                        (down) " "
                        (fmt::plural(
                            down,
                            "AI service is not answering",
                            "AI services are not answering"
                        ))
                    },
                    link: Some(("See AI services", "/ai")),
                });
            }
            match budget {
                Ok(amount) if view.spend.micro_usd > budget_micro(*amount) => {
                    rows.push(NeedRow {
                        text: html! {
                            (fmt::usd(view.spend.micro_usd)) " spent this month, over the "
                            (fmt::usd(budget_micro(*amount))) " budget"
                        },
                        link: Some(("See usage", "/usage")),
                    });
                }
                Ok(_) => {}
                Err(_) => rows.push(unreadable()),
            }
        }
        Err(_) => rows.push(unreadable()),
    }
    match plugins {
        Ok(plugins) => {
            let changed = plugins
                .iter()
                .filter(|plugin| plugin.approval == PluginApprovalState::Changed)
                .count() as u64;
            if changed > 0 {
                rows.push(NeedRow {
                    text: html! {
                        (changed) " " (fmt::plural(changed, "plugin", "plugins"))
                        " changed since approval"
                    },
                    link: Some(("Review plugins", "/plugins")),
                });
            }
        }
        Err(_) => rows.push(unreadable()),
    }
    if rows.is_empty() {
        return html! {
            section {
                h2 { "Needs you" }
                p { "Nothing needs you." }
            }
        };
    }
    html! {
        section {
            h2 { "Needs you" }
            ul class="needs" {
                @for row in rows {
                    li {
                        (row.text)
                        @if let Some((label, href)) = row.link {
                            a href=(href) { (label) }
                        }
                    }
                }
            }
        }
    }
}

/// The budget in micro-USD: the port's dollars rounded once, so the comparison
/// with the spend stays integer.
pub(super) fn budget_micro(amount: f64) -> u64 {
    (amount.max(0.0) * 1_000_000.0).round() as u64
}
