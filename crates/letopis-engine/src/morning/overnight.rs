//! The Overnight section of the morning message: what the
//! dream night did — from the stored report (`dream:report:<date>`) — how many
//! proposals wait, the pages the night kept, and the budget warning
//! line when it fired since yesterday's morning. At most four lines, each
//! capped like the rest of the message (R13). The count and the budget echo do not need
//! the report: without one, the morning simply carries the rest — or
//! nothing at all.

use crate::budget::WARNED_PREFIX;
use crate::deps::Deps;
use crate::dream::{DreamReport, ModuleStatus, REPORT_PREFIX, average_below_doubtful, doubtful};
use crate::error::EngineError;
use jiff::civil::{Date, Time};
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::UndoTarget;
use letopis_core::chat::{Button, ButtonAction};
use letopis_core::ids::RunId;
use std::str::FromStr;

/// Longest one line may be: short chat status lines are capped at 200 characters (R13).
const LINE_CAP: usize = 200;

/// The tidy note's first line.
const TIDY_PREFIX: &str = "Overnight I tidied: ";

/// The Overnight section as it goes into the morning message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overnight {
    /// The section's chat lines, at most four: the main line ("Overnight: …"), the
    /// budget-skip note, the grader's doubtful line and the budget warning — only
    /// the ones with something to say.
    pub lines: Vec<String>,
    /// The push body's line: the main line alone — counts only (the push may be a
    /// public ntfy.sh server), never proposal titles or summaries, and never the budget
    /// lines. `None` when the section has no main line.
    pub push_line: Option<String>,
    /// The buttons the section carries: one "Undo tidy" for the tidy note's run.
    pub buttons: Vec<Button>,
    /// True when the night has something worth naming on its own (the tidy note,
    /// a budget warning, a budget stop, a grader note). Housekeeping alone never is.
    pub worth_naming: bool,
}

/// Builds the Overnight section for the morning of `today`: last night's report
/// (when there is one) and — when it fired since yesterday's morning — the budget
/// warning line. The budget echo does **not** need the report. Only the night's own
/// lines (stopped early, the grader) come from the report; housekeeping (pages,
/// summaries) and the proposal count say nothing. A store failure travels.
///
/// # Errors
///
/// [`EngineError::Store`] when a store read fails.
pub async fn build(deps: &Deps, today: Date) -> Result<Overnight, EngineError> {
    let report = load_report(deps, today).await?;
    let budget_warning_text = budget_warning(deps, today).await?;
    let has_budget_warning = budget_warning_text.is_some();
    let grader_text = report.as_ref().filter(|r| !r.quiet).and_then(grader_line);
    let has_budget_stop = report
        .as_ref()
        .is_some_and(|r| !r.quiet && budget_stopped(r));
    // The tidy note the 01:00 pass left for today: shown unless its run was undone
    // since.
    let tidy = match super::kv::load_tidy_note(deps, today).await? {
        Some(note) if !run_undone(deps, note.run).await? => Some(note),
        _ => None,
    };
    let worth_naming =
        tidy.is_some() || has_budget_warning || has_budget_stop || grader_text.is_some();
    // The section's lines: the tidy note first, then the notes that are their own
    // lines.
    let mut lines: Vec<String> = Vec::new();
    let mut push_line: Option<String> = None;
    let mut buttons: Vec<Button> = Vec::new();
    if let Some(note) = tidy {
        let main = cap(&format!("{TIDY_PREFIX}{}", note.header));
        push_line = Some(main.clone());
        lines.push(main);
        lines.extend(
            note.details
                .iter()
                .map(|detail| cap(&format!("- {detail}"))),
        );
        if note.more > 0 {
            lines.push(format!("…and {} more", note.more));
        }
        buttons.push(Button {
            label: "Undo tidy".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(note.run)),
        });
    }
    // A module the budget stopped: its own line, not part of the main one.
    if has_budget_stop {
        lines.push(cap("Dreaming stopped early (budget)."));
    }
    // The grader's line: weak evidence, its own line, shown only when
    // the night's grades average below 3 — chat only, never the push (the push
    // carries the main line alone).
    if let Some(line) = grader_text {
        lines.push(cap(&line));
    }
    // The budget warning that fired since yesterday's morning: it
    // does not need the report either.
    if let Some(text) = budget_warning_text {
        lines.push(cap(&text));
    }
    Ok(Overnight {
        lines,
        push_line,
        buttons,
        worth_naming,
    })
}

/// Whether the run's changes were all undone since: an undone tidy run is not
/// reported. A run with no changes reads as not undone.
///
/// # Errors
///
/// [`EngineError::Store`] when the read fails.
async fn run_undone(deps: &Deps, run: RunId) -> Result<bool, EngineError> {
    let changes = deps.store.run_changes(run).await?;
    Ok(!changes.is_empty() && changes.iter().all(|change| change.undone_at.is_some()))
}

/// The night's report under `dream:report:<date>`, `None` when there is none —
/// or one that cannot be read: a corrupt report is logged and reads as no report, the
/// morning simply says nothing about the night.
///
/// # Errors
///
/// [`EngineError::Store`] when the kv read fails.
async fn load_report(deps: &Deps, today: Date) -> Result<Option<DreamReport>, EngineError> {
    let key = format!("{REPORT_PREFIX}{today}");
    let Some(value) = deps.store.kv_get(&key).await? else {
        return Ok(None);
    };
    match serde_json::from_value::<DreamReport>(value) {
        Ok(report) => Ok(Some(report)),
        Err(e) => {
            tracing::warn!(
                error = %e, key,
                "the night's report cannot be read; the morning says nothing about it"
            );
            Ok(None)
        }
    }
}

/// The grader's line: weak evidence, shown only when last night's grades
/// average below 3 — "Dreaming's grader flagged 2 of 5 changes as doubtful". `None`
/// when there are no grades (the grader did not run, or stored none) or the average
/// holds at or above the mark; the grades never approve or undo anything.
fn grader_line(report: &DreamReport) -> Option<String> {
    if report.grades.is_empty() || !average_below_doubtful(&report.grades) {
        return None;
    }
    Some(format!(
        "Dreaming's grader flagged {} of {} changes as doubtful.",
        doubtful(&report.grades),
        report.grades.len()
    ))
}

/// Whether the budget stopped a module: one skipped with reason `budget`, or
/// one that started and stopped at the budget — the run's own calls or the monthly one.
fn budget_stopped(report: &DreamReport) -> bool {
    report.modules.iter().any(|entry| {
        entry.status == ModuleStatus::Stopped
            || (entry.status == ModuleStatus::Skipped && entry.reason.as_deref() == Some("budget"))
    })
}

/// The budget warning line when it fired since yesterday's morning message went out:
/// the month's `budget:warned:<YYYY-MM>` mark carries the line
/// itself. The window opens where the earlier morning message **actually**
/// went out ([`morning_window_start`]). A warning that fired after that has not
/// been shown to the user yet. This month's and yesterday's month's marks are
/// both read (the warning may have fired across the month boundary); the newest
/// that qualifies wins. An older mark carries no text: it says nothing.
///
/// # Errors
///
/// [`EngineError::Store`] when a kv read fails.
async fn budget_warning(deps: &Deps, today: Date) -> Result<Option<String>, EngineError> {
    let Some(since) = morning_window_start(deps, today).await? else {
        return Ok(None);
    };
    let Some(yesterday) = yesterday(today) else {
        return Ok(None);
    };
    let this_month = today.strftime("%Y-%m").to_string();
    let last_month = yesterday.strftime("%Y-%m").to_string();
    let mut best: Option<(Timestamp, String)> = None;
    for month in [this_month, last_month] {
        let Some(value) = deps
            .store
            .kv_get(&format!("{WARNED_PREFIX}{month}"))
            .await?
        else {
            continue;
        };
        let at = value
            .get("at")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| Timestamp::from_str(raw).ok());
        let text = value.get("text").and_then(serde_json::Value::as_str);
        let (Some(at), Some(text)) = (at, text) else {
            continue; // An older mark without a text: it says nothing.
        };
        if at < since {
            continue; // Fired before yesterday's morning: yesterday's message had it.
        }
        if best.as_ref().is_none_or(|(best_at, _)| at > *best_at) {
            best = Some((at, text.to_string()));
        }
    }
    Ok(best.map(|(_, text)| text))
}

/// When the morning window opens for `today`: where yesterday's morning message
/// **actually** went out — the send time recorded in `morning:sent:<yesterday>`,
/// else the configured `morning_at` on yesterday, else yesterday's midnight
/// local. Shared by the budget echo and the "I stopped asking about" line, so both open where the last message really was.
///
/// # Errors
///
/// [`EngineError::Store`] when a kv read fails.
pub(crate) async fn morning_window_start(
    deps: &Deps,
    today: Date,
) -> Result<Option<Timestamp>, EngineError> {
    let tz = deps.clock.time_zone();
    let Some(yesterday) = yesterday(today) else {
        return Ok(None);
    };
    let recorded = deps
        .store
        .kv_get(&format!("{}{yesterday}", super::SENT_PREFIX))
        .await?
        .and_then(|value| value.as_str().and_then(|raw| Timestamp::from_str(raw).ok()));
    let midnight = tz.to_timestamp(Time::MIN.to_datetime(yesterday)).ok();
    Ok(recorded
        .or_else(|| {
            deps.morning_at
                .and_then(|at| tz.to_timestamp(at.to_datetime(yesterday)).ok())
        })
        .or(midnight))
}

/// Yesterday's date, `None` only when the day has no yesterday (the calendar edge).
fn yesterday(today: Date) -> Option<Date> {
    today.checked_sub(SignedDuration::from_hours(24)).ok()
}

/// Cuts a line to [`LINE_CAP`] characters, char-safely (R13).
fn cap(line: &str) -> String {
    crate::text::cut(line, LINE_CAP)
}
