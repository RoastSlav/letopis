//! The run's scorecard: what the run sent and did, per day and in total, plus the
//! text lint over every outbound message. Written next to the log as
//! `scorecard.json` and printed as a short table.

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr;

use jiff::Timestamp;
use letopis_core::change::RunKind;
use letopis_core::chat::ButtonAction;
use serde::Serialize;

use letopis_engine::deps::Store;

use crate::recording_chat::{Event, Kind, RecordingChat};

use super::run::Report;
use super::run::millis;
use super::step::SimError;

mod lint;

pub use lint::LintHit;

/// How far back a card counts as a repeat: seven days, in seconds.
const REPEAT_WINDOW_SECS: i64 = 7 * 24 * 60 * 60;

/// One sim day's numbers.
#[derive(Debug, Serialize)]
pub struct DayStats {
    /// The local day, "YYYY-MM-DD".
    pub day: String,
    /// Messages sent that day.
    pub messages: usize,
    /// Proposal cards sent that day.
    pub proposal_cards: usize,
    /// Review cards sent that day.
    pub review_cards: usize,
    /// Other cards (receipts and the like) sent that day.
    pub other_cards: usize,
    /// Cards answered that day: a press step hit a card that day.
    pub answered: usize,
    /// Cards about a subject already carded in the previous 7 days.
    pub repeats: usize,
}

/// A receipt edit carrying the check pass's `-# check:` lines.
#[derive(Debug, Serialize)]
pub struct CheckCorrection {
    /// The receipt message's number.
    pub message: u64,
    /// How many check edits folded into that receipt.
    pub count: usize,
}

/// The run's totals.
#[derive(Debug, Serialize)]
pub struct Totals {
    /// Changes the tidy runs made.
    pub tidy_changes: usize,
    /// Tidy runs the user undid.
    pub tidy_undone: usize,
    /// The check-pass corrections, per receipt.
    pub check_corrections: Vec<CheckCorrection>,
    /// Expectations that passed.
    pub expectations_passed: usize,
    /// Expectations that failed.
    pub expectations_failed: usize,
    /// Optional presses skipped because no match was found.
    pub skipped_presses: usize,
    /// Job failures (retries), by kind.
    pub job_failures: BTreeMap<String, u32>,
    /// Jobs given up, by kind.
    pub job_given_up: BTreeMap<String, u32>,
    /// Wall time per step kind, in milliseconds.
    pub step_times: BTreeMap<String, u64>,
    /// Wall time spent in model calls, in milliseconds.
    pub model_time_ms: u64,
}

/// The whole scorecard.
#[derive(Debug, Serialize)]
pub struct Scorecard {
    /// Per-day numbers, oldest day first.
    pub days: Vec<DayStats>,
    /// The run's totals.
    pub totals: Totals,
    /// The text-lint hits, in log order.
    pub lint: Vec<LintHit>,
}

/// Builds the scorecard from the chat log, the run's report and the store.
///
/// # Errors
///
/// [`SimError::Store`] when the change log cannot be read.
pub async fn build(
    chat: &RecordingChat,
    report: &Report,
    store: &dyn Store,
) -> Result<Scorecard, SimError> {
    let events = chat.events();
    let days = day_stats(&events, store, &report.presses).await;
    let (tidy_changes, tidy_undone) = tidy_counts(store).await?;
    let totals = Totals {
        tidy_changes,
        tidy_undone,
        check_corrections: check_corrections(&events),
        expectations_passed: report.expectations.iter().filter(|e| e.passed).count(),
        expectations_failed: report.expectations.iter().filter(|e| !e.passed).count(),
        skipped_presses: report.skipped_presses,
        job_failures: report.job_failures.clone(),
        job_given_up: report.job_given_up.clone(),
        step_times: report
            .step_times
            .iter()
            .map(|(kind, time)| (kind.clone(), millis(*time)))
            .collect(),
        model_time_ms: millis(report.model_time),
    };
    let lint = lint::lint_events(&events);
    Ok(Scorecard { days, totals, lint })
}

/// The tidy runs' changes and how many the user undid.
async fn tidy_counts(store: &dyn Store) -> Result<(usize, usize), SimError> {
    let runs = store
        .recent_runs(Some(RunKind::Tidy), 1000)
        .await
        .map_err(SimError::Store)?;
    Ok((
        runs.iter().map(|run| run.changes).sum(),
        runs.iter().filter(|run| run.undone).count(),
    ))
}

/// The check-pass corrections: receipt edits carrying `-# check:` lines, per receipt.
fn check_corrections(events: &[Event]) -> Vec<CheckCorrection> {
    let mut counts: BTreeMap<u64, usize> = BTreeMap::new();
    for event in events {
        if event.kind == Kind::Edit
            && event.text.contains("-# check: ")
            && let Some(target) = event.target.as_deref().and_then(|t| t.parse().ok())
        {
            *counts.entry(target).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .map(|(message, count)| CheckCorrection { message, count })
        .collect()
}

/// What a card's buttons say it is: a proposal, a review card, or something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardKind {
    /// A proposal card: Accept / Reject / Not now.
    Proposal,
    /// A review card: Done / Not now / Not doing it.
    Review,
    /// Any other card: receipts and the like.
    Other,
}

/// The card kind of a send's buttons: proposal first, then review, then other.
fn card_kind(event: &Event) -> Option<CardKind> {
    let mut kind = None;
    for button in &event.buttons {
        let Some(action) = ButtonAction::decode(&button.action) else {
            continue;
        };
        match action {
            ButtonAction::Proposal { .. } => kind = Some(CardKind::Proposal),
            ButtonAction::Card { .. } if kind.is_none() => kind = Some(CardKind::Review),
            _ if kind.is_none() => kind = Some(CardKind::Other),
            _ => {}
        }
    }
    kind
}

/// The item ids a card's buttons carry: the subject it is about.
fn card_items(event: &Event) -> Vec<letopis_core::ids::ItemId> {
    event
        .buttons
        .iter()
        .filter_map(|button| ButtonAction::decode(&button.action))
        .filter_map(|action| match action {
            ButtonAction::Card { item, .. } => Some(item),
            _ => None,
        })
        .collect()
}

/// The subject item ids of a card: a proposal card's evidence items, looked up from
/// the store; every other card's button items.
async fn card_subjects(
    event: &Event,
    kind: CardKind,
    store: &dyn Store,
) -> Vec<letopis_core::ids::ItemId> {
    if kind != CardKind::Proposal {
        return card_items(event);
    }
    let mut evidence = Vec::new();
    for button in &event.buttons {
        let Some(ButtonAction::Proposal { id, .. }) = ButtonAction::decode(&button.action) else {
            continue;
        };
        if let Ok(Some(proposal)) = store.get_proposal(id).await {
            evidence.extend(proposal.evidence);
        }
    }
    evidence
}

/// The per-day numbers: messages, cards by kind, answered cards and repeats.
async fn day_stats(
    events: &[Event],
    store: &dyn Store,
    presses: &[super::run::PressRecord],
) -> Vec<DayStats> {
    let mut days: BTreeMap<String, DayStats> = BTreeMap::new();
    // The messages already carded, oldest first: (time, item ids).
    let mut carded: Vec<(Timestamp, Vec<letopis_core::ids::ItemId>)> = Vec::new();
    for event in events {
        if event.kind != Kind::Send {
            continue;
        }
        let Some(day) = event.at.get(..10) else {
            continue;
        };
        let entry = days.entry(day.to_string()).or_insert_with(|| DayStats {
            day: day.to_string(),
            messages: 0,
            proposal_cards: 0,
            review_cards: 0,
            other_cards: 0,
            answered: 0,
            repeats: 0,
        });
        entry.messages += 1;
        let Some(kind) = card_kind(event) else {
            continue;
        };
        match kind {
            CardKind::Proposal => entry.proposal_cards += 1,
            CardKind::Review => entry.review_cards += 1,
            CardKind::Other => entry.other_cards += 1,
        }
        // A card is a repeat when its subject was carded in the previous 7 days:
        // review and other cards by their buttons' items, proposal cards by their
        // evidence.
        let items = card_subjects(event, kind, store).await;
        let Some(at) = event_time(event) else {
            continue;
        };
        let repeat = carded.iter().any(|(when, seen)| {
            *when < at
                && at.as_second() - when.as_second() <= REPEAT_WINDOW_SECS
                && seen.iter().any(|item| items.contains(item))
        });
        if repeat {
            entry.repeats += 1;
        }
        carded.push((at, items));
    }
    // Answered: the run's presses, counted on the day each press hit a card. Edits
    // that are not presses — check-pass corrections and the like — never count. A
    // press on a day the log never sent on still counts: the day comes from the
    // press itself.
    for press in presses {
        let entry = days.entry(press.day.clone()).or_insert_with(|| DayStats {
            day: press.day.clone(),
            messages: 0,
            proposal_cards: 0,
            review_cards: 0,
            other_cards: 0,
            answered: 0,
            repeats: 0,
        });
        entry.answered += 1;
    }
    days.into_values().collect()
}

/// An event's time, parsed from its log line; `None` when it is not a time.
pub(super) fn event_time(event: &Event) -> Option<Timestamp> {
    Timestamp::from_str(&event.at).ok()
}

impl Scorecard {
    /// Writes the scorecard as JSON to `path`.
    ///
    /// # Errors
    ///
    /// [`SimError::Write`] when the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<(), SimError> {
        let text = serde_json::to_string_pretty(self).map_err(|e| SimError::Write {
            path: path.to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        })?;
        std::fs::write(path, text).map_err(|e| SimError::Write {
            path: path.to_path_buf(),
            source: e,
        })
    }

    /// Prints the short table: one line per day, the totals and the lint hits.
    #[allow(
        clippy::print_stdout,
        reason = "the scorecard table is the owner's window into the run"
    )]
    pub fn print(&self) {
        println!("sim scorecard:");
        println!("  day          msgs  cards p/r/o  answered  repeats");
        for day in &self.days {
            println!(
                "  {:12} {:4}  {:>5}/{:>1}/{:>1}        {:>4}      {:>4}",
                day.day,
                day.messages,
                day.proposal_cards,
                day.review_cards,
                day.other_cards,
                day.answered,
                day.repeats
            );
        }
        println!(
            "  totals: tidy {} changes ({} runs undone), {} check corrections, \
             expectations {} passed / {} failed, jobs {} retries / {} given up",
            self.totals.tidy_changes,
            self.totals.tidy_undone,
            self.totals.check_corrections.len(),
            self.totals.expectations_passed,
            self.totals.expectations_failed,
            self.totals.job_failures.values().sum::<u32>(),
            self.totals.job_given_up.values().sum::<u32>()
        );
        let step_times: Vec<String> = self
            .totals
            .step_times
            .iter()
            .map(|(kind, ms)| format!("{kind}={ms}ms"))
            .collect();
        println!(
            "  step times: {}, model calls: {}ms",
            step_times.join(", "),
            self.totals.model_time_ms
        );
        println!("  lint: {} hits", self.lint.len());
        for hit in &self.lint {
            println!("    #{} {}: {}", hit.message, hit.kind, hit.detail);
        }
    }
}
