//! Every line the collector prints, in one module. The binary has no logging framework:
//! its output is the interface, so the print lints are allowed here and only here. The
//! report lines are built here as plain strings, so tests can check them without
//! spawning the binary.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the collector is a CLI binary; printing its results and errors is its whole interface"
)]

use crate::hub_settings::{Reason, Settings};
use crate::sources::chat;
use crate::upload::UploadOutcome;
use crate::{DryReport, FoldersSummary, RunReport};

/// One line on stdout.
pub fn line(text: &str) {
    println!("{text}");
}

/// One line on stderr.
pub fn err_line(text: &str) {
    eprintln!("{text}");
}

/// The settings line the run prints before its report lines: where the settings
/// came from. A hard failure (unreachable, refused, invalid) says why and what to
/// do; a dry run adds that the hub's exclusions are not applied, because it sends
/// nothing anyway and goes on with the local file.
pub fn settings_line(settings: &Settings, dry_run: bool) -> String {
    match settings {
        Settings::Remote(applied) => {
            let mut members = Vec::new();
            if applied.firefox {
                members.push("firefox");
            }
            if applied.folders {
                members.push("folders");
            }
            format!("settings: from the hub ({})", members.join(", "))
        }
        Settings::Local(reason) => {
            let (why, hard) = match reason {
                Reason::Disabled => ("--no-hub-settings", false),
                Reason::NoSection => ("no hub section", false),
                Reason::Unreachable(_) => ("unreachable", true),
                Reason::Rejected => ("the token was refused", true),
                Reason::Invalid => ("not valid", true),
            };
            if !hard {
                format!("settings: local file ({why})")
            } else if dry_run {
                format!(
                    "settings: could not be read from the hub ({why}); the hub's exclusions are not applied. Use --no-hub-settings to run with the local file."
                )
            } else {
                format!(
                    "settings: could not be read from the hub ({why}); nothing was sent. Use --no-hub-settings to run with the local file."
                )
            }
        }
    }
}

/// The dry-run report as lines: counts and hosts only, never full URLs or paths.
pub fn dry_run_lines(report: &DryReport) -> Vec<String> {
    let mut lines = Vec::new();
    match &report.firefox {
        Some(firefox) => {
            lines.push(format!(
                "firefox: {} records after visit id {}",
                firefox.count, firefox.after_visit_id
            ));
            for host in &firefox.hosts {
                lines.push(format!("  {host}"));
            }
            skipped_rows(&mut lines, firefox.skipped_bad_dates);
        }
        None => lines.push("firefox: not run".to_string()),
    }
    match &report.folders {
        Some(summary) => {
            lines.push(format!("folders: {} records to send", summary.count));
            walk_warnings(&mut lines, summary);
        }
        None => lines.push("folders: not run".to_string()),
    }
    lines
}

/// The run report as lines: what was sent, what the hub answered, and the walk
/// warnings — counts only, never paths or text.
pub fn run_lines(report: &RunReport) -> Vec<String> {
    let mut lines = Vec::new();
    match &report.firefox {
        Some(firefox) => lines.push(format!(
            "firefox: {} records in {} batches (inserted {}, updated {}, unchanged {})",
            firefox.records, firefox.batches, firefox.inserted, firefox.updated, firefox.unchanged
        )),
        None => lines.push("firefox: not run".to_string()),
    }
    match &report.folders {
        Some(outcome) => lines.push(format!(
            "folders: {} records in {} batches (inserted {}, updated {}, unchanged {})",
            outcome.records, outcome.batches, outcome.inserted, outcome.updated, outcome.unchanged
        )),
        None => lines.push("folders: not run".to_string()),
    }
    if let Some(summary) = &report.folders_walk {
        walk_warnings(&mut lines, summary);
    }
    skipped_rows(&mut lines, report.skipped_bad_dates);
    lines
}

/// The import dry-run lines: counts only — never content.
pub fn import_dry_run_lines(source: &str, summary: &chat::Summary) -> Vec<String> {
    let mut lines = vec![format!(
        "{source}: {} records to send, {} skipped",
        summary.records, summary.skipped
    )];
    no_time_lines(&mut lines, summary);
    skipped_row_lines(&mut lines, summary);
    lines
}

/// The import run lines: what was sent, what the hub answered, and the skip counts.
pub fn import_run_lines(
    source: &str,
    outcome: &UploadOutcome,
    summary: &chat::Summary,
) -> Vec<String> {
    let mut lines = vec![format!(
        "{source}: {} records in {} batches (inserted {}, updated {}, unchanged {})",
        outcome.records, outcome.batches, outcome.inserted, outcome.updated, outcome.unchanged
    )];
    no_time_lines(&mut lines, summary);
    skipped_row_lines(&mut lines, summary);
    lines
}

/// Notes messages the readers skipped for no usable time.
fn no_time_lines(lines: &mut Vec<String>, summary: &chat::Summary) {
    if summary.skipped_no_time > 0 {
        lines.push(format!(
            "  {} messages skipped: no usable time",
            summary.skipped_no_time
        ));
    }
}

/// Notes message rows the readers skipped for a wrong shape.
fn skipped_row_lines(lines: &mut Vec<String>, summary: &chat::Summary) {
    if summary.skipped_rows > 0 {
        lines.push(format!(
            "  {} message rows skipped: wrong shape",
            summary.skipped_rows
        ));
    }
}

/// The folders walk warnings: the `max_files` stop and the skip counts.
fn walk_warnings(lines: &mut Vec<String>, summary: &FoldersSummary) {
    if summary.truncated {
        lines.push(format!(
            "folders: stopped at max_files ({})",
            summary.files_seen
        ));
    }
    if summary.unreadable_dirs > 0 {
        lines.push(format!(
            "  {} unreadable dirs skipped",
            summary.unreadable_dirs
        ));
    }
    if summary.skipped_names > 0 {
        lines.push(format!(
            "  {} non-UTF-8 names skipped",
            summary.skipped_names
        ));
    }
    if summary.skipped_files > 0 {
        lines.push(format!(
            "  {} unreadable files skipped",
            summary.skipped_files
        ));
    }
}

/// Notes rows the source skipped for a NULL or out-of-range `visit_date`.
fn skipped_rows(lines: &mut Vec<String>, skipped: usize) {
    if skipped > 0 {
        lines.push(format!(
            "  {skipped} rows skipped: visit_date NULL or out of range"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::UploadOutcome;

    #[test]
    fn the_import_lines_carry_the_skip_counts() {
        let summary = crate::sources::chat::Summary {
            units: 1,
            records: 2,
            skipped: 1,
            skipped_rows: 3,
            skipped_no_time: 4,
        };
        let lines = import_dry_run_lines("claude", &summary);
        assert!(
            lines
                .iter()
                .any(|line| line == "claude: 2 records to send, 1 skipped"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  4 messages skipped: no usable time"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  3 message rows skipped: wrong shape"),
            "{lines:?}"
        );
    }

    #[test]
    fn the_run_lines_carry_the_walk_warnings() {
        let report = RunReport {
            firefox: None,
            folders: Some(UploadOutcome {
                batches: 1,
                records: 2,
                inserted: 2,
                updated: 0,
                unchanged: 0,
            }),
            folders_walk: Some(FoldersSummary {
                count: 2,
                files_seen: 2,
                truncated: true,
                unreadable_dirs: 1,
                skipped_names: 2,
                skipped_files: 3,
            }),
            skipped_bad_dates: 0,
        };
        let lines = run_lines(&report);
        assert!(
            lines
                .iter()
                .any(|line| line == "folders: stopped at max_files (2)"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  1 unreadable dirs skipped"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  2 non-UTF-8 names skipped"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  3 unreadable files skipped"),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line
                == "folders: 2 records in 1 batches (inserted 2, updated 0, unchanged 0)"),
            "{lines:?}"
        );
    }

    #[test]
    fn settings_line_says_where_settings_came_from() {
        use crate::hub_settings::Applied;
        // Every Settings value, and both dry-run modes for the hard failures.
        let cases = [
            (
                Settings::Remote(Applied {
                    firefox: true,
                    folders: true,
                }),
                false,
                "settings: from the hub (firefox, folders)",
            ),
            (
                Settings::Remote(Applied {
                    firefox: true,
                    folders: false,
                }),
                false,
                "settings: from the hub (firefox)",
            ),
            (
                Settings::Remote(Applied {
                    firefox: false,
                    folders: true,
                }),
                false,
                "settings: from the hub (folders)",
            ),
            (
                Settings::Local(Reason::Disabled),
                false,
                "settings: local file (--no-hub-settings)",
            ),
            (
                Settings::Local(Reason::NoSection),
                false,
                "settings: local file (no hub section)",
            ),
            (
                Settings::Local(Reason::Unreachable(None)),
                false,
                "settings: could not be read from the hub (unreachable); nothing was sent. Use --no-hub-settings to run with the local file.",
            ),
            (
                Settings::Local(Reason::Rejected),
                false,
                "settings: could not be read from the hub (the token was refused); nothing was sent. Use --no-hub-settings to run with the local file.",
            ),
            (
                Settings::Local(Reason::Invalid),
                false,
                "settings: could not be read from the hub (not valid); nothing was sent. Use --no-hub-settings to run with the local file.",
            ),
            (
                Settings::Local(Reason::Unreachable(None)),
                true,
                "settings: could not be read from the hub (unreachable); the hub's exclusions are not applied. Use --no-hub-settings to run with the local file.",
            ),
            (
                Settings::Local(Reason::Rejected),
                true,
                "settings: could not be read from the hub (the token was refused); the hub's exclusions are not applied. Use --no-hub-settings to run with the local file.",
            ),
            (
                Settings::Local(Reason::Invalid),
                true,
                "settings: could not be read from the hub (not valid); the hub's exclusions are not applied. Use --no-hub-settings to run with the local file.",
            ),
        ];
        for (settings, dry_run, expected) in cases {
            assert_eq!(
                settings_line(&settings, dry_run),
                expected,
                "{settings:?} with dry_run {dry_run}"
            );
        }
    }
}
