//! The "System" section and the sections inside it: models, saved
//! counts, spend, jobs table and the sources' notes — the `<details>` "System",
//! open by itself when something in it is wrong (a model down, a job failed in
//! the last 24 h, the spend over the budget) and closed when nothing is. A
//! failed job's error text follows the session's show-sensitive switch.

use jiff::tz::TimeZone;
use letopis_core::ports::AdminError;
use letopis_core::status::StatusView;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::list::{Col, Role, list};
use crate::pages::ai;
use crate::pages::jobs_table;

use super::needs::budget_micro;

/// Whether this month's spend is over the budget: `None` when the
/// budget read failed, `Some(true)` when it is over.
fn over_budget(view: &StatusView, budget: &Result<f64, AdminError>) -> Option<bool> {
    let amount = budget.as_ref().ok().copied()?;
    Some(view.spend.micro_usd > budget_micro(amount))
}

/// The section: open when something in it is wrong — a model down, a job
/// failed in the last 24 h, the spend over the budget; a queued or running job
/// is normal — and closed when nothing is. The status read
/// failed: the section stands open with its one line inside.
pub(super) fn system(
    status: &Result<StatusView, AdminError>,
    budget: &Result<f64, AdminError>,
    show_sensitive: bool,
    tz: &TimeZone,
) -> Markup {
    let wrong = match status {
        Ok(view) => {
            let failed = view.jobs.total(|c| c.failed);
            let failed_shown = if failed > 0 {
                failed
            } else {
                view.jobs.failed.len() as u32
            };
            view.providers.iter().any(|p| !p.up)
                || failed_shown > 0
                || over_budget(view, budget) == Some(true)
        }
        Err(_) => true,
    };
    let inner = match status {
        Ok(view) => html! {
            (models(view))
            (saved(view, tz))
            (spend(view))
            (jobs(view, tz, show_sensitive))
            (notes(view))
        },
        Err(_) => html! {
            p { "Could not read this." }
        },
    };
    html! {
        @if wrong {
            details class="system" open {
                summary {
                    h2 { "System" }
                }
                (inner)
            }
        } @else {
            details class="system" {
                summary {
                    h2 { "System" }
                }
                (inner)
            }
        }
    }
}

/// AI services (through the one list component): every
/// provider's state and trust in the /ai page's own words — "Answering",
/// "Not answering: …", the sensitive sentence — the name linking to `/ai`,
/// where the provider's card stands.
fn models(view: &StatusView) -> Markup {
    let cols = [
        Col::new("Service", Role::Title),
        Col::new("State", Role::Status),
        Col::new("Trust", Role::Text),
    ];
    let rows: Vec<Vec<Markup>> = view
        .providers
        .iter()
        .map(|provider| {
            vec![
                html! {
                    a href="/ai" { (provider.name) }
                },
                html! {
                    @if provider.up {
                        (labels::provider_answering())
                    } @else {
                        (labels::provider_not_answering_state())
                        @if let Some(detail) = &provider.detail {
                            ": " (fmt::cut(detail, ai::DETAIL_CHARS))
                        }
                    }
                },
                html! {
                    @if provider.trusted {
                        (labels::provider_may_see_sensitive_line())
                    } @else {
                        (labels::provider_never_sensitive_line())
                    }
                },
            ]
        })
        .collect();
    html! {
        section {
            h3 { "AI services" }
            (list("AI services", &cols, rows))
        }
    }
}

/// Saved: the counts as one small list like the services' — the
/// messages saved in the last 24 hours, the things kept, and the entries from
/// the user's computers with the last collection as its date; that last line
/// stands only when there are any.
fn saved(view: &StatusView, tz: &TimeZone) -> Markup {
    let cols = [
        Col::new("What", Role::Title),
        Col::new("How many", Role::Num).bare(),
        Col::new("Last collected", Role::Date),
    ];
    let mut rows: Vec<Vec<Markup>> = vec![
        vec![
            html! { "Messages saved in the last 24 hours" },
            html! { (view.captures_24h) },
            Markup::default(),
        ],
        vec![
            html! { "Things kept" },
            html! { (view.live_items) },
            Markup::default(),
        ],
    ];
    if let Some(passive) = &view.passive {
        rows.push(vec![
            html! { "Entries from your computers" },
            html! { (passive.count) },
            html! { (fmt::local(passive.at, tz)) },
        ]);
    }
    html! {
        section {
            h3 { "Saved" }
            (list("Saved", &cols, rows))
        }
    }
}

/// Spend: this month's cloud spend, then the unpriced and failed
/// parts, each only when non-zero — the same small list's look.
fn spend(view: &StatusView) -> Markup {
    let spend = &view.spend;
    let cols = [
        Col::new("What", Role::Title),
        Col::new("How much", Role::Num).bare(),
    ];
    let mut rows: Vec<Vec<Markup>> = vec![vec![
        html! { "Cloud spend this month" },
        html! { (fmt::usd(spend.micro_usd)) },
    ]];
    if spend.unpriced > 0 {
        rows.push(vec![html! { "Unpriced calls" }, html! { (spend.unpriced) }]);
    }
    if spend.failed_unpriced > 0 {
        rows.push(vec![
            html! { "Failed attempts" },
            html! { (spend.failed_unpriced) },
        ]);
    }
    html! {
        section {
            h3 { "Spend" }
            (list("Spend", &cols, rows))
        }
    }
}

/// Jobs: `Jobs: idle` when nothing is queued, running or failed; otherwise the
/// shared queue table ([`jobs_table`]). A failed row carries kind and
/// time only unless the session shows sensitive; then the tries and the cut
/// error join it. The section carries `id="jobs"` — Home's "See the jobs"
/// link lands here.
fn jobs(view: &StatusView, tz: &TimeZone, show_sensitive: bool) -> Markup {
    let jobs = &view.jobs;
    if jobs_table::is_idle(jobs) {
        return html! {
            section id="jobs" {
                h3 { "Jobs" }
                p { "Jobs: idle" }
            }
        };
    }
    html! {
        section id="jobs" {
            h3 { "Jobs" }
            (jobs_table::jobs_overview_table(jobs, tz, show_sensitive))
        }
    }
}

/// Notes: the registered status sources' lines, in their order.
fn notes(view: &StatusView) -> Markup {
    if view.notes.is_empty() {
        return Markup::default();
    }
    html! {
        section {
            h3 { "Notes" }
            ul {
                @for note in &view.notes {
                    li { (note) }
                }
            }
        }
    }
}
