//! The queue overview table: the one renderer for [`JobsOverview`],
//! moved out of the status page so the status page and the
//! usage page share it. No total row; an idle overview renders nothing and the
//! caller prints its own idle line ("Jobs: idle" on the status page, "The queue
//! is idle." on `/usage`).
//!
//! The failed lines carry the tries and the cut error only when `show_sensitive`
//! is true: an error can quote the user's text, so every page passes the
//! session's "show sensitive" switch (the status page and
//! `/usage` alike), and with it off the line carries kind and time only.
//! Times are local (`fmt::local`), never UTC.

use jiff::tz::TimeZone;
use letopis_core::job::{JobKind, JobsOverview};
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::list::{Col, Role, list};

/// The longest failed-job error the table shows, in characters.
const ERROR_CHARS: usize = 200;

/// Whether the overview is idle, the rule the status page used before the
/// table moved here: nothing queued, nothing running and
/// nothing failed in the counts, and no failed line. A row of finished jobs
/// only counts as idle.
#[must_use]
pub fn is_idle(overview: &JobsOverview) -> bool {
    overview.total(|c| c.queued) == 0
        && overview.total(|c| c.running) == 0
        && overview.total(|c| c.failed) == 0
        && overview.failed.is_empty()
}

/// The queue table (through the one list component): one row per
/// `counts` entry — kind, queued, running, done (24 h), failed (24 h) — the
/// failed count over zero wearing the `is-bad` span inside its cell, and
/// under it one line per failed job: `<kind> failed <local time>`, plus
/// ` after <attempts>/<max_attempts> tries: <cut(error, 200)>` when
/// `show_sensitive`. Empty markup for an idle overview ([`is_idle`]).
#[must_use]
pub fn jobs_overview_table(overview: &JobsOverview, tz: &TimeZone, show_sensitive: bool) -> Markup {
    if is_idle(overview) {
        return Markup::default();
    }
    let cols = [
        Col::new("Kind", Role::Title),
        Col::new("Queued", Role::Num),
        Col::new("Running", Role::Num),
        Col::new("Done (24 h)", Role::Num),
        Col::new("Failed (24 h)", Role::Num),
    ];
    let rows: Vec<Vec<Markup>> = overview
        .counts
        .iter()
        .map(|count| {
            vec![
                job_cell(&count.kind),
                html! { (count.queued) },
                html! { (count.running) },
                html! { (count.done) },
                if count.failed > 0 {
                    html! { span class="is-bad" { (count.failed) } }
                } else {
                    html! { (count.failed) }
                },
            ]
        })
        .collect();
    html! {
        (list("Jobs", &cols, rows))
        @if !overview.failed.is_empty() {
            ul {
                @for job in &overview.failed {
                    li {
                        (job_cell(&job.kind)) " failed " (fmt::local(job.at, tz))
                        @if show_sensitive {
                            " after " (job.attempts) "/" (job.max_attempts)
                            " tries: " (fmt::cut(&job.error, ERROR_CHARS))
                        }
                    }
                }
            }
        }
    }
}

/// One job kind as the table shows it: its plain label when one of
/// [`JobKind`]'s constants names it, the raw name in `code` otherwise — a
/// plugin's own kind is open text, escaped by maud.
fn job_cell(kind: &JobKind) -> Markup {
    match labels::job(kind) {
        Some(label) => html! { (label) },
        None => html! { code { (kind.as_str()) } },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::TimeZone;
    use letopis_core::ids::JobId;
    use letopis_core::job::{FailedJob, JobCount, JobKind};
    use letopis_testkit::fixtures;

    /// An overview with one count row and one failed job.
    fn busy() -> JobsOverview {
        JobsOverview {
            counts: vec![JobCount {
                kind: JobKind::process_capture(),
                queued: 1,
                running: 2,
                done: 3,
                failed: 4,
            }],
            failed: vec![FailedJob {
                id: JobId::new(),
                kind: JobKind::embed(),
                error: "boom".to_string(),
                attempts: 3,
                max_attempts: 5,
                at: fixtures::ts("2026-12-08T09:45:00Z"),
            }],
        }
    }

    /// one row per kind, with its counts.
    #[test]
    fn renders_one_row_per_kind() {
        let mut overview = busy();
        overview.counts.push(JobCount {
            kind: JobKind::tidy(),
            queued: 0,
            running: 0,
            done: 1,
            failed: 0,
        });
        let markup = jobs_overview_table(&overview, &TimeZone::UTC, true).into_string();
        assert!(markup.contains("Processing a message"), "{markup}");
        assert!(markup.contains("Tidying up"), "{markup}");
        assert!(
            markup.contains("<td role=\"cell\" data-label=\"Queued\" class=\"list-num\">1</td>"),
            "{markup}"
        );
        assert_eq!(markup.matches("<tr role=\"row\">").count(), 3, "{markup}");
    }

    /// The failed count over zero wears the `is-bad` span inside its cell; zero stays plain.
    #[test]
    fn a_nonzero_failed_cell_has_the_bad_class() {
        let markup = jobs_overview_table(&busy(), &TimeZone::UTC, true).into_string();
        assert!(
            markup.contains("<span class=\"is-bad\">4</span>"),
            "{markup}"
        );
        let mut overview = busy();
        overview.counts[0].failed = 0;
        overview.failed.clear();
        let markup = jobs_overview_table(&overview, &TimeZone::UTC, true).into_string();
        assert!(
            markup.contains(
                "<td role=\"cell\" data-label=\"Failed (24 h)\" class=\"list-num\">0</td>"
            ),
            "{markup}"
        );
        assert!(!markup.contains("class=\"is-bad\""), "{markup}");
    }

    /// The failed line: kind, local time, tries and the cut error — a 500-char
    /// error is cut to 200 plus `…`.
    #[test]
    fn failed_jobs_are_listed_with_attempts_time_and_a_cut_error() {
        let mut overview = busy();
        overview.failed[0].error = "x".repeat(500);
        let markup = jobs_overview_table(&overview, &TimeZone::UTC, true).into_string();
        assert!(
            markup.contains("Computing embeddings failed 2026-12-08 09:45"),
            "{markup}"
        );
        assert!(markup.contains("after 3/5 tries"), "{markup}");
        assert!(markup.contains(&"x".repeat(200)), "{markup}");
        assert!(!markup.contains(&"x".repeat(201)), "{markup}");
        assert!(
            markup.contains(&format!("{}…", "x".repeat(200))),
            "{markup}"
        );
    }

    /// An idle overview renders nothing and is idle: nothing queued, running or
    /// failed, and no failed line. A row of finished jobs only counts as idle
    /// (the old rule the table kept when it moved).
    #[test]
    fn an_idle_overview_renders_nothing_and_is_idle() {
        let overview = JobsOverview {
            counts: Vec::new(),
            failed: Vec::new(),
        };
        assert!(is_idle(&overview));
        assert!(
            jobs_overview_table(&overview, &TimeZone::UTC, true)
                .0
                .is_empty()
        );
        let done_only = JobsOverview {
            counts: vec![JobCount {
                kind: JobKind::tidy(),
                queued: 0,
                running: 0,
                done: 3,
                failed: 0,
            }],
            failed: Vec::new(),
        };
        assert!(is_idle(&done_only));
        assert!(
            jobs_overview_table(&done_only, &TimeZone::UTC, true)
                .0
                .is_empty()
        );
    }

    /// An unknown job kind shows its own name escaped, in `code`: a plugin's kind is open text — no label, no markup.
    #[test]
    fn an_unknown_job_kind_shows_its_own_name_escaped() {
        let mut overview = busy();
        overview.counts[0].kind = JobKind("<weird_kind>".to_string());
        overview.failed[0].kind = JobKind("<weird_kind>".to_string());
        let markup = jobs_overview_table(&overview, &TimeZone::UTC, true).into_string();
        assert!(
            markup.contains("<code>&lt;weird_kind&gt;</code>"),
            "{markup}"
        );
        assert!(!markup.contains("<weird_kind>"), "{markup}");
    }

    /// Kinds and errors are third-party text: escaped, never markup.
    #[test]
    fn kinds_and_errors_are_escaped() {
        let mut overview = busy();
        overview.counts[0].kind = JobKind("<script>x</script>".to_string());
        overview.failed[0].error = "<script>y</script>".to_string();
        let markup = jobs_overview_table(&overview, &TimeZone::UTC, true).into_string();
        assert!(
            markup.contains("&lt;script&gt;x&lt;/script&gt;"),
            "{markup}"
        );
        assert!(
            markup.contains("&lt;script&gt;y&lt;/script&gt;"),
            "{markup}"
        );
        assert!(!markup.contains("<script"), "{markup}");
    }

    /// No inline style anywhere: the page's CSS classes only.
    #[test]
    fn no_style_attribute() {
        let markup = jobs_overview_table(&busy(), &TimeZone::UTC, true).into_string();
        assert!(!markup.contains("style="), "{markup}");
    }
}
