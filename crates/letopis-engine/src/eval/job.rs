//! The `eval` job handler: runs the golden set on scratch stores,
//! stores the report in `kv`, and sends the user the total, the old total and
//! the cases that got worse — by their `/tests` number. One job runs at a time
//! (the worker claims one; `/eval` refuses while one is queued), and the auto-
//! run only queues when the quick-pass config changed (the hub's check).

use crate::deps::Deps;
use crate::eval::{EvalReport, ScratchStores, render_worst_first, run};
use crate::home::send_home;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use letopis_core::chat::Outbound;
use letopis_core::job::Job;
use serde::{Deserialize, Serialize};

/// The `kv` key the last report lives under: the auto-run compares
/// the new total and the cases that got worse against it.
pub const LAST_KEY: &str = "eval:last";

/// Room reserved for the "…and N more" line that may end the table (a wide N,
/// plus its newline).
const MORE_LINE_ROOM: usize = 20;

/// How many of the worse/better case numbers the summary lists before "…".
const MAX_LISTED: usize = 3;

/// The last report as `kv` holds it: the total and every scored case's score,
/// by case id. Cases come and go; ids do not change, so the comparison is by
/// id and the numbers shown are the current `/tests` numbers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastReport {
    /// The total (the mean of the case scores).
    pub total: f64,
    /// Every scored case, by id.
    pub cases: Vec<LastCase>,
}

/// One scored case of the last report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastCase {
    /// The case id, as a string.
    pub id: String,
    /// Its score.
    pub score: f64,
}

/// The `eval` job handler: the golden set, run and reported. A run that could
/// not read the store is a [`JobFailure::Retry`] (the morning message's
/// pattern); an empty set completes without sending. Once the report is saved
/// in `kv`, a failed Discord send is logged and the job finishes
/// — retrying would re-run every model call to re-send one message. A job
/// that comes back a second time is not re-run: it tells the
/// owner and gives up, so an interrupted run never blocks `/eval` forever.
pub struct EvalJob {
    deps: Deps,
    scratch: ScratchStores,
}

impl EvalJob {
    /// A handler over `deps`, with `scratch` making the fresh store per case.
    pub fn new(deps: Deps, scratch: ScratchStores) -> Self {
        Self { deps, scratch }
    }

    /// The report as `kv` holds it: the total and the scored cases.
    fn to_last(report: &EvalReport) -> LastReport {
        LastReport {
            total: report.total,
            cases: report
                .cases
                .iter()
                .filter_map(|case| {
                    case.score.map(|score| LastCase {
                        id: case.id.to_string(),
                        score,
                    })
                })
                .collect(),
        }
    }

    /// The previous report from `kv`, `None` when there is none or it does not
    /// parse (an older shape): the first run has no "was".
    async fn previous(&self) -> Result<Option<LastReport>, JobFailure> {
        let stored = self
            .deps
            .store
            .kv_get(LAST_KEY)
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        Ok(stored.and_then(|value| serde_json::from_value::<LastReport>(value).ok()))
    }

    /// Runs the set, stores the report and sends it to the user's channel:
    /// the total, the old total, the cases that got worse by number, and the
    /// table worst cases first — within one message.
    async fn run_and_report(&self) -> Result<(), JobFailure> {
        let cases = self
            .deps
            .store
            .golden_cases()
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        if cases.is_empty() {
            return Ok(());
        }
        let report = run(&self.deps, &cases, &self.scratch).await;
        let previous = self.previous().await?;
        let text = render_message(&report, previous.as_ref());
        // A budget-stopped run is partial: it must not overwrite
        // the last full report in `kv` — the user still gets the message, and
        // the next run compares against the report from before the budget ran
        // out.
        if !report.budget_stopped {
            let value = serde_json::to_value(Self::to_last(&report))
                .map_err(|e| JobFailure::GiveUp(e.to_string()))?;
            self.deps
                .store
                .kv_set(LAST_KEY, &value)
                .await
                .map_err(|e| JobFailure::Retry(e.to_string()))?;
        }
        if self.deps.home.is_empty() {
            tracing::info!("eval: no home channel; the report was not sent");
            return Ok(());
        }
        // The report is saved (unless the run stopped on the budget): a failed
        // send is logged and the job finishes — a retry would
        // re-run every model call to re-send one message.
        if let Err(error) = send_home(&*self.deps.chat, &self.deps.home, |home| {
            Outbound::text(home.clone(), text.clone())
        })
        .await
        {
            tracing::warn!(
                error = %error,
                "eval: the report could not be sent; the job finishes anyway"
            );
        }
        Ok(())
    }

    /// An interrupted run: the cases are **not** re-run. The
    /// owner is told to run `/eval` again, and the job gives up — finishing the
    /// row releases the unique key, so the next `/eval` queues. Returns the
    /// [`JobFailure::GiveUp`] for the caller.
    async fn interrupted(&self) -> JobFailure {
        if self.deps.home.is_empty() {
            tracing::info!("eval: interrupted, no home channel; the note was not sent");
        } else if let Err(error) = send_home(&*self.deps.chat, &self.deps.home, |home| {
            Outbound::text(home.clone(), INTERRUPTED_NOTE)
        })
        .await
        {
            tracing::warn!(
                error = %error,
                "eval: the interrupted note could not be sent"
            );
        }
        JobFailure::GiveUp(
            "the eval was interrupted; the owner is asked to run /eval again".to_string(),
        )
    }
}

/// The note an interrupted eval sends: the run did not finish,
/// the cases are not re-run, and the user decides whether to run `/eval`
/// again.
const INTERRUPTED_NOTE: &str = "The last eval was interrupted — run /eval again.";

#[async_trait]
impl JobHandler for EvalJob {
    /// Runs the job: the golden set, the report to the user, the report in
    /// `kv`. A job that comes back a second time (`job.attempt > 1` — a hub
    /// restart mid-run, a timeout) is **not** re-run: it tells the user and
    /// gives up, finishing the row so the unique key is released and a new
    /// `/eval` can queue. Store failures retry; an empty set
    /// completes.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        if job.attempt > 1 {
            return Err(self.interrupted().await);
        }
        self.run_and_report().await
    }
}

/// The report message: the summary line — "Filing tests: 0.86 (was 0.91) —
/// worse on 2 cases (#3, #7)" — then the table, worst cases first, cut to one
/// message with the cases that do not fit counted.
fn render_message(report: &EvalReport, previous: Option<&LastReport>) -> String {
    let mut lines = vec![summary_line(report, previous)];
    let mut used = lines[0].chars().count();
    let table = render_worst_first(report);
    for line in table.lines() {
        // The "…and N more" line that may end the table stays in reserve.
        if used + line.chars().count() + 1 + MORE_LINE_ROOM > crate::commands::REPLY_LIMIT {
            break;
        }
        used += line.chars().count() + 1;
        lines.push(line.to_string());
    }
    let shown = lines.len() - 1;
    let total = table.lines().count();
    if shown < total {
        lines.push(format!("…and {} more", total - shown));
    }
    lines.join("\n")
}

/// The summary line: the total, the old total when there is one, and the cases
/// that got worse or better by number (the `/tests` numbers), or "unchanged".
fn summary_line(report: &EvalReport, previous: Option<&LastReport>) -> String {
    let mut line = format!("Filing tests: {:.2}", report.total);
    match previous {
        None => line.push_str(" (no earlier report)"),
        Some(previous) => {
            line.push_str(&format!(" (was {:.2})", previous.total));
            let (worse, better) = compared(report, previous);
            if !worse.is_empty() {
                line.push_str(&format!(
                    " — worse on {} case{} ({})",
                    worse.len(),
                    crate::text::plural_s(worse.len()),
                    numbers(&worse)
                ));
            } else if !better.is_empty() {
                line.push_str(&format!(
                    " — better on {} case{} ({})",
                    better.len(),
                    crate::text::plural_s(better.len()),
                    numbers(&better)
                ));
            } else {
                line.push_str(" — unchanged");
            }
        }
    }
    if report.budget_stopped {
        line.push_str(" — budget: the run stopped early");
    }
    line
}

/// The `/tests` numbers of the cases that got worse and the ones that got
/// better than the previous report, by case id. A case with no previous score
/// (new since) is in neither.
fn compared(report: &EvalReport, previous: &LastReport) -> (Vec<usize>, Vec<usize>) {
    let mut worse = Vec::new();
    let mut better = Vec::new();
    for case in &report.cases {
        let Some(score) = case.score else { continue };
        let id = case.id.to_string();
        let Some(old) = previous.cases.iter().find(|old| old.id == id) else {
            continue;
        };
        if score < old.score {
            worse.push(case.number);
        } else if score > old.score {
            better.push(case.number);
        }
    }
    (worse, better)
}

/// The numbers as "#3, #7", at most [`MAX_LISTED`] then "…".
fn numbers(list: &[usize]) -> String {
    let shown: Vec<String> = list
        .iter()
        .take(MAX_LISTED)
        .map(|n| format!("#{n}"))
        .collect();
    let mut out = shown.join(", ");
    if list.len() > MAX_LISTED {
        out.push_str(", …");
    }
    out
}
