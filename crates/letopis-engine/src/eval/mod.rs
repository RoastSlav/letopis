//! The golden-set runner: every golden case runs through the
//! quick pass on a scratch store, and the result is scored deterministically,
//! field by field — no model judges the judge.
//!
//! A case runs against a **fresh scratch store** seeded with only what the case
//! carries (its items and its recent conversation), so context-dependent cases
//! run as they happened and the real store is never touched: no writes, no
//! vault, no chat, no ntfy. Model calls respect sensitivity — a `Sensitive`
//! case files at `Sensitive`, so only a local provider can answer. Cases
//! run one at a time; when the monthly budget refuses a call the run
//! reports `budget` and stops.
//!
//! Scoring ([`score`]) matches expected items to produced items by best title
//! similarity, then per field: kind, status, due (date equality), topics
//! (Jaccard), project and person (title equality), plus strength and
//! waiting_on when the expectation names them. Updates count: an expected item
//! whose title names a seeded item must be met by updating that item, not by
//! filing a new one.

pub mod job;
pub mod score;

pub use job::{EvalJob, LAST_KEY, LastCase, LastReport};
pub use score::{CaseScore, Produced, mean, score_case};

use crate::deps::{Deps, Store};
use letopis_core::error::ModelError;
use letopis_core::golden::{GoldenCase, GoldenKind};
use letopis_core::ids::GoldenCaseId;
use letopis_core::item::Sensitivity;
use serde::Serialize;
use std::sync::Arc;

mod case;

/// What makes a fresh scratch store for one case: the runner calls it once per
/// case, so every case runs against an empty store seeded only with what the
/// case carries. The hub wires [`letopis_memory::MemoryStore`]; the engine's
/// tests wire the testkit's (re-exported) one.
pub type ScratchStores = Arc<dyn Fn() -> Arc<dyn Store> + Send + Sync>;

/// One case's line in the report.
#[derive(Debug, Clone, Serialize)]
pub struct CaseReport {
    /// The case.
    pub id: GoldenCaseId,
    /// Its number in the list it was given in (1-based) — the `/tests` number.
    pub number: usize,
    /// What it scores.
    pub kind: GoldenKind,
    /// The capture text, as it came (capped at render).
    pub capture: String,
    /// 0–1, `None` when the case could not be run.
    pub score: Option<f64>,
    /// Why it could not be run, capped; "budget" for a budget refusal.
    pub error: Option<String>,
    /// True when the case was **skipped** rather than failed: a `Sensitive`
    /// case with no local model to answer it. A skipped case
    /// is left out of the total — there is nothing to measure there.
    pub skipped: bool,
    /// The first mismatching field, "missing item" or "extra item"; `None`
    /// when nothing is off.
    pub first_mismatch: Option<&'static str>,
}

/// The whole run: one line per case, in the order the cases were given, then
/// the total.
#[derive(Debug, Clone, Serialize)]
pub struct EvalReport {
    /// One line per case that was run or tried, in case order.
    pub cases: Vec<CaseReport>,
    /// The mean over the cases that were not skipped: a scored case counts its
    /// score, a failed one counts 0; 0.0 when nothing counts.
    pub total: f64,
    /// True when the monthly budget refused a call and the run stopped early:
    /// the cases after it were not run.
    pub budget_stopped: bool,
}

/// Runs every golden case through the quick pass, one at a time, each against
/// a fresh scratch store from `scratch`, and scores the result. A case whose
/// model call fails counts 0 in the total and the run goes on
/// — except a `Sensitive` case with no local model to answer it, which is
/// **skipped** and left out of the total; a budget refusal stops the
/// run and is reported ([`EvalReport::budget_stopped`]). The real store is
/// never written: cases come in as arguments, everything else happens on
/// scratch stores.
#[must_use]
pub async fn run(deps: &Deps, cases: &[GoldenCase], scratch: &ScratchStores) -> EvalReport {
    let mut reports: Vec<CaseReport> = Vec::with_capacity(cases.len());
    let mut budget_stopped = false;
    for (index, case) in cases.iter().enumerate() {
        let number = index + 1;
        match case::run_case(deps, scratch, case).await {
            Ok(outcome) => reports.push(CaseReport {
                id: case.id,
                number,
                kind: case.kind,
                capture: case.capture_text.clone(),
                score: Some(outcome.score),
                error: None,
                skipped: false,
                first_mismatch: outcome.first_mismatch,
            }),
            Err(error) => {
                let budget = crate::budget::is_budget_refusal(&error);
                // A Sensitive case with no local model to answer it is not a
                // failure of the set — there is nothing to measure there — so
                // it is skipped and left out of the total.
                let skipped = case.sensitivity == Sensitivity::Sensitive
                    && matches!(
                        error,
                        crate::error::EngineError::Model(ModelError::Unavailable { .. })
                    );
                reports.push(CaseReport {
                    id: case.id,
                    number,
                    kind: case.kind,
                    capture: case.capture_text.clone(),
                    score: None,
                    error: Some(crate::text::cap_line(&error.to_string(), ERROR_CAP)),
                    skipped,
                    first_mismatch: None,
                });
                if budget {
                    budget_stopped = true;
                    break;
                }
            }
        }
    }
    // Errors count 0: a case that could not run is a case that
    // failed, so it drags the total down; only the skipped Sensitive-no-local-
    // model cases are left out — there is nothing to measure there.
    let counted: Vec<f64> = reports
        .iter()
        .filter(|report| !report.skipped)
        .map(|report| report.score.unwrap_or(0.0))
        .collect();
    EvalReport {
        cases: reports,
        total: mean(&counted),
        budget_stopped,
    }
}

/// Whether the total is below `min` — `letopis eval --min <score>` exits 1
/// then; the exit code is 0 otherwise, whatever the scores.
#[must_use]
pub fn is_below(report: &EvalReport, min: f64) -> bool {
    report.total < min
}

/// How much of a case's capture text one table line shows.
const CAPTURE_CAP: usize = 48;
/// How much of an error one table line shows (chat status lines cap at 200,
/// R13).
const ERROR_CAP: usize = 200;

/// The score table: one line per case (number, kind, capture, score, first
/// mismatching field), then the total — the `letopis eval` output and the
/// Discord reply's body.
#[must_use]
pub fn render_table(report: &EvalReport) -> String {
    let mut lines: Vec<String> = report.cases.iter().map(render_line).collect();
    lines.push(format!(
        "total: {:.2} ({} case{})",
        report.total,
        report.cases.len(),
        crate::text::plural_s(report.cases.len())
    ));
    if report.budget_stopped {
        lines.push("budget: the monthly budget refused a call; the run stopped early.".to_string());
    }
    lines.join("\n")
}

/// The case lines with the **worst cases first** — the Discord reply's body
/// (`/eval` and the auto-run): a case that could not be run counts as 0 and
/// comes first, ties by number. No total line: the summary carries it.
#[must_use]
pub fn render_worst_first(report: &EvalReport) -> String {
    let mut ordered: Vec<&CaseReport> = report.cases.iter().collect();
    ordered.sort_by(|a, b| {
        let score_a = a.score.unwrap_or(0.0);
        let score_b = b.score.unwrap_or(0.0);
        score_a
            .total_cmp(&score_b)
            .then_with(|| a.number.cmp(&b.number))
    });
    ordered
        .iter()
        .map(|case| render_line(case))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The report as JSON, for machines (`--json`): the same lines, structured.
#[must_use]
pub fn render_json(report: &EvalReport) -> String {
    serde_json::to_string(report)
        .unwrap_or_else(|_| "{\"error\": \"the report did not serialize\"}".to_string())
}

/// One case's table line.
fn render_line(case: &CaseReport) -> String {
    let capture = crate::text::cap_line(&case.capture, CAPTURE_CAP);
    match case.score {
        Some(score) => {
            let mismatch = match case.first_mismatch {
                Some(field) => format!(" ({field})"),
                None => String::new(),
            };
            format!(
                "{}. {} \"{capture}\" — {score:.2}{mismatch}",
                case.number,
                case.kind.as_str()
            )
        }
        None if case.skipped => format!(
            "{}. {} \"{capture}\" — skipped (sensitive, no local model)",
            case.number,
            case.kind.as_str()
        ),
        None => format!(
            "{}. {} \"{capture}\" — error: {}",
            case.number,
            case.kind.as_str(),
            case.error.as_deref().unwrap_or("did not run")
        ),
    }
}
