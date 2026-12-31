//! The nightly dreaming run: one `dream` job inside the quiet window.
//! It checks a free wake gate — no model call — and skips quiet nights; then its modules
//! run in the order the hub composes them ([`Dream::with_modules`]). The night's report
//! is stored for the morning notes. When the night completes, the `proposals`
//! job is queued: the open proposal cards go out tonight, keyed per date
//! so the night never queues twice.

mod gate;
pub mod grader;
mod grades;
pub mod knowledge;
pub mod pages;
mod report;
mod resume;
mod run;
pub mod same_person;
mod schedule;
mod settings;
pub mod summaries;
#[cfg(test)]
mod testutil;
mod tidy;

pub use gate::{GateCounts, LAST_RUN_KEY};
pub use grader::GraderModule;
pub use grades::{Grade, average_below_doubtful, doubtful};
pub use knowledge::KnowledgeModule;
pub use pages::PagesModule;
pub use report::{DreamReport, REPORT_PREFIX, RETAINED_REPORTS};
pub use resume::{DONE_PREFIX, DoneState, Progress, ProgressSink};
pub use run::{Budget, BudgetModels, DreamRun, ModuleEntry, ModuleReport, ModuleStatus};
pub use same_person::{SamePerson, SamePersonModule};
pub use settings::DreamSettings;
pub use summaries::SummariesModule;
pub use tidy::TidyModule;

use crate::budget::is_budget_refusal;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::ids::RunId;
use letopis_core::job::{Job, JobKind};
use std::sync::Arc;
use std::time::Duration;

/// A model call plus its one repair (R13): a module that needs a call never starts with
/// fewer left.
pub(crate) const CALLS_WITH_REPAIR: u32 = 2;

/// How long a module waits for the interactive job queue to drain before it starts
/// (Dreaming never interferes with interactive work).
const INTERACTIVE_WAIT: SignedDuration = SignedDuration::from_mins(2);
/// How often the queue is polled during that wait. The two-minute bound is the Clock's
/// (rule R14), so tests can fake it; the poll itself is a short real sleep.
const POLL: Duration = Duration::from_secs(2);
/// Longest a module error kept in the report: short reasons are capped at 300 chars
/// (R13).
const ERROR_CAP: usize = 300;
/// Attempts for the `proposals` job the completed night queues: a
/// chat send can fail transiently; three tries and the night is done either way.
const PROPOSALS_ATTEMPTS: u32 = 3;

/// A piece of the dream run: one kind of nightly work, reported in the night's report.
#[async_trait]
pub trait DreamModule: Send + Sync {
    /// The module's name (in the report).
    fn name(&self) -> &'static str;
    /// A reason the module must not run tonight: `Some` when the module
    /// is not set up for the run — the grader with no model configured. The run
    /// records the module as skipped with that reason and the night goes on; the
    /// module's `run` is never called. The default is `None`: every module runs.
    fn skip_reason(&self) -> Option<&'static str> {
        None
    }
    /// The model calls the module needs to finish: one for a module that makes a single
    /// call, two for one that may spend a call on a repair of an invalid reply (R13).
    /// The run skips a module with fewer calls left — reason `budget` — instead of
    /// letting it spend its last call on a repair it cannot finish.
    /// The default is one.
    fn min_calls(&self) -> u32 {
        1
    }
    /// Whether the module is advisory: its work is a weak signal the
    /// night does not depend on — the grader's grades. An advisory module that is
    /// skipped, stopped or failed never holds the night: the watermark still moves
    /// and the night's proposal cards still go out. The default is `false`: every
    /// other module's failure holds the night.
    fn advisory(&self) -> bool {
        false
    }
    /// Runs the module over `ctx`: its clock time, the remaining budget and the deps
    /// whose model calls spend that budget.
    ///
    /// # Errors
    ///
    /// Whatever the module's work reports; a failing module is logged and the night
    /// goes on — the next module still runs.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError>;
}

/// The nightly dreaming run: the wake gate, then the modules in order, then the report.
pub struct Dream {
    deps: Deps,
    settings: DreamSettings,
    modules: Vec<Arc<dyn DreamModule>>,
}

impl Dream {
    /// A dream run over `deps` with the default module (tidy). The hub composes the
    /// full module list with [`with_modules`], and the modules run in that order.
    pub fn new(deps: Deps, settings: DreamSettings) -> Self {
        Self {
            deps,
            settings,
            modules: vec![Arc::new(TidyModule::new())],
        }
    }

    /// Replaces the module list (tests, and later units adding modules).
    pub fn with_modules(mut self, modules: Vec<Arc<dyn DreamModule>>) -> Self {
        self.modules = modules;
        self
    }

    /// The names of the composed modules, in run order: what the hub's
    /// tests read to check the dream they built carries the modules it should.
    #[must_use]
    pub fn module_names(&self) -> Vec<&'static str> {
        self.modules.iter().map(|module| module.name()).collect()
    }

    /// One dream run for the night of `date` — the job's own date,
    /// not the clock's today: a retry after midnight still belongs to its
    /// night. The wake gate decides the night, the modules run in order, the report is
    /// stored, and the watermark moves only when the night completed — every module
    /// that is not advisory ran. A completed night queues
    /// the `proposals` job, so the open proposal cards go out tonight.
    /// A disabled dream (`[dreaming] enabled = false`) completes without doing
    /// anything.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails. Module failures are
    /// logged inside, not returned: one bad module does not lose the night. (The gate
    /// itself calls no model; the modules' calls spend the run's budget.)
    pub async fn run(&self, date: Date) -> Result<(), EngineError> {
        let now = self.deps.clock.now();
        if !self.settings.enabled {
            tracing::info!("dreaming is disabled ([dreaming] enabled = false); the job completes");
            return Ok(());
        }
        let deadline = self.deadline(date, now);
        // The wake gate: free and deterministic, no model call.
        let Some(counts) = gate::evaluate(&self.deps).await? else {
            report::save(&self.deps, &DreamReport::quiet(date, now)).await?;
            self.set_last_run(now).await?;
            DoneState::prune_others(&self.deps, date).await?;
            // A quiet night still completes — the open proposals left
            // from before still get their cards tonight.
            self.enqueue_proposals(date, now).await;
            tracing::info!("dream: quiet night, no module ran");
            return Ok(());
        };
        tracing::info!(
            captures = counts.captures,
            review_answers = counts.review_answers,
            corrections = counts.corrections,
            undone_runs = counts.undone_runs,
            "dream: the night wakes"
        );
        // The modules, in order, every model call spending the run's budget. A retried
        // dream resumes: modules already recorded in `dream:done:<date>` are
        // skipped and their report lines reused, and the budget is what is left.
        let done = DoneState::load(&self.deps, date).await?.unwrap_or_default();
        // One run id for the whole night: the note carries it, so a retry keeps it,
        // and every proposal the modules store is recorded under it. The grader's
        // sample start is the night's own first start, not the retry's.
        let run_id = done.run_id.unwrap_or_else(RunId::new);
        let started = done.started.unwrap_or(now);
        let spent = done.calls_used.min(self.settings.max_model_calls);
        let budget = Arc::new(Budget::new(self.settings.max_model_calls - spent));
        // Progress is recorded after every model call and before every module:
        // a module killed mid-run still counts its calls, and a retry spends
        // only what is truly left.
        let progress = Arc::new(Progress::new(
            self.deps.clone(),
            date,
            self.settings.max_model_calls,
            budget.clone(),
            done.modules.clone(),
            run_id,
            started,
        ));
        let mut deps = self.deps.clone();
        deps.models = Arc::new(
            BudgetModels::new(self.deps.models.clone(), budget.clone())
                .with_progress(progress.clone()),
        );
        let mut run = DreamRun::new(deps, run_id, started, deadline, budget);
        for module in &self.modules {
            let name = module.name();
            // Already completed in an earlier attempt: reuse its report line, no call.
            if let Some(entry) = done.modules.iter().find(|e| e.name == name) {
                run.push(entry.clone());
                continue;
            }
            // The calls spent so far, recorded before the module starts.
            progress.checkpoint().await;
            let entry = self.one_module(module, &mut run).await;
            run.push(entry.clone());
            progress.record(&entry);
            progress.checkpoint().await;
        }
        let report = DreamReport::woke(date, now, counts, run.entries().to_vec());
        report::save(&self.deps, &report).await?;
        // The watermark moves only when the night completed: every module that is not
        // advisory ran. An advisory module — the grader, whose grades
        // are a weak signal — is left out of the check: skipped for budget, stopped at
        // the reserve or failed, it never holds the night. A night with a failed,
        // skipped or stopped *other* module keeps the watermark, so the next night
        // tries again. A quiet night still advances it.
        let complete = self
            .modules
            .iter()
            .zip(run.entries())
            .all(|(module, entry)| module.advisory() || entry.status == ModuleStatus::Ran);
        if complete {
            self.set_last_run(now).await?;
            // Expire old undecided proposals at the end of the night (not in the morning render).
            if let Err(e) = crate::proposals::sweep_stale_proposals(&self.deps).await {
                tracing::warn!(error = %e, "could not sweep stale proposals at the end of the night");
            }
            // The night is over — queue tonight's proposal cards. The
            // key is the cards day, so a re-run of the same night queues once.
            self.enqueue_proposals(date, now).await;
        } else {
            tracing::warn!("the dream night did not complete; the watermark stays");
        }
        // Drop any earlier night's progress note; this night's stays for a retry.
        DoneState::prune_others(&self.deps, date).await?;
        Ok(())
    }

    /// The watermark: when the last completed dream run ended (a quiet night counts).
    async fn set_last_run(&self, now: Timestamp) -> Result<(), EngineError> {
        let value = serde_json::Value::String(now.to_string());
        self.deps.store.kv_set(LAST_RUN_KEY, &value).await?;
        Ok(())
    }

    /// One module: the window and budget checks, the interactive-first wait, then the
    /// run. A module that errors does not lose the night: it is logged and the next
    /// module still runs.
    async fn one_module(&self, module: &Arc<dyn DreamModule>, run: &mut DreamRun) -> ModuleEntry {
        let name = module.name();
        // A module not set up for tonight (the grader with no model
        // configured) is skipped with its reason — no budget check, no wait, no
        // call. The night goes on with the other modules.
        if let Some(reason) = module.skip_reason() {
            return ModuleEntry::skipped(name, reason);
        }
        // A module that needs no model call is checked against the window only:
        // the budget never holds it back — it runs on a spent budget. A module
        // that needs calls is checked against both, before and after the wait.
        if module.min_calls() == 0 {
            if !run.window_open() {
                return ModuleEntry::skipped(name, "window ended");
            }
        } else {
            if !run.budget_left() {
                return skip_entry(name, run);
            }
            // A module that needs more calls than remain (a call plus its repair)
            // would spend the run's last call on a repair it cannot finish: it is
            // skipped with reason `budget` instead. The window is open —
            // `budget_left` just checked it — so this is a budget skip, not a
            // window one.
            if run.remaining_calls() < module.min_calls() {
                return ModuleEntry::skipped(name, "budget");
            }
        }
        // Interactive first: the user's captures and checks go before the dream.
        wait_for_interactive(run.deps()).await;
        if module.min_calls() == 0 {
            if !run.window_open() {
                return ModuleEntry::skipped(name, "window ended");
            }
        } else if !run.budget_left() {
            return skip_entry(name, run);
        }
        // The refusals before this module's run: an error counts as a budget stop
        // only when a call was refused during this module's own run, so an earlier
        // module's refusal never hides a later module's error.
        let refusals_before = run.budget().refusals();
        let result = module.run(run).await;
        // The grades a module recorded move into its entry; taking them
        // here, whatever the outcome, keeps a module that errored from leaking
        // them into the next one's.
        let grades = run.take_grades();
        match result {
            // The detail is a report line like any error: capped at ERROR_CAP (R13).
            Ok(report) => {
                let mut entry =
                    ModuleEntry::ran(name, report.detail.map(|d| crate::text::cut(&d, ERROR_CAP)));
                entry.grades = grades;
                entry
            }
            // The monthly budget refused the call: the module stopped
            // cleanly — the report says "budget", like the run's own call budget.
            Err(e) if is_budget_refusal(&e) => {
                tracing::warn!(
                    module = name,
                    "a dream module stopped at the monthly budget"
                );
                ModuleEntry::stopped(name)
            }
            // The budget ran out mid-module: it stopped cleanly, it did not fail —
            // only when the module needs calls and a call was refused during its
            // own run.
            Err(_) if module.min_calls() > 0 && run.budget().refusals() > refusals_before => {
                tracing::warn!(
                    module = name,
                    "a dream module stopped at the model call budget"
                );
                ModuleEntry::stopped(name)
            }
            Err(e) => {
                tracing::error!(module = name, error = %e, "a dream module failed; the night goes on");
                ModuleEntry::failed(name, crate::text::cut(&e.to_string(), ERROR_CAP))
            }
        }
    }
}

/// Why a module did not start: the window ended, or the budget is used up.
fn skip_entry(name: &str, run: &DreamRun) -> ModuleEntry {
    if run.now() >= run.deadline() {
        ModuleEntry::skipped(name, "window ended")
    } else {
        ModuleEntry::skipped(name, "budget")
    }
}

/// The job kinds that count as interactive: the user's captures and checks.
fn interactive_kinds() -> Vec<JobKind> {
    vec![JobKind::process_capture(), JobKind::check_capture()]
}

/// Waits up to [`INTERACTIVE_WAIT`] for the interactive job queue to drain before a
/// module starts. The bound is the Clock's (rule R14), so tests can
/// fake it; a running model call is never paused — the wait happens between modules
/// only. Only jobs whose run time has passed count: a retry backing off into the
/// future does not hold the dream up. A queue that will not drain, or a
/// count that fails, starts the module anyway.
async fn wait_for_interactive(deps: &Deps) {
    let Some(bound) = deps.clock.now().checked_add(INTERACTIVE_WAIT).ok() else {
        return;
    };
    let kinds = interactive_kinds();
    loop {
        let queued = match deps.store.queued(&kinds, deps.clock.now()).await {
            Ok(queued) => queued,
            Err(e) => {
                tracing::error!(error = %e, "could not check the job queue; the dream module starts");
                return;
            }
        };
        if queued == 0 {
            return;
        }
        if deps.clock.now() >= bound {
            tracing::warn!(
                queued,
                "the interactive queue is still busy; the dream module starts anyway"
            );
            return;
        }
        tokio::time::sleep(POLL).await;
    }
}

#[async_trait]
impl JobHandler for Dream {
    /// Runs the `dream` job: the nightly dreaming run. The scheduler enqueues
    /// `dream:<date>` with that unique key and skips a key the queue has seen in any
    /// state, so only one job per day exists. The run is anchored to the job's
    /// own date, so a retry after midnight still belongs to its
    /// night. Module errors are handled inside [`run`](Self::run) — one bad module does
    /// not lose the night; a store outage is a [`JobFailure::Retry`].
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let date =
            crate::worker::key_date(job, "dream:").unwrap_or_else(|| self.deps.clock.today());
        match self.run(date).await {
            Ok(()) => Ok(()),
            // A report that cannot be serialized is a bug; everything else may yet succeed.
            Err(EngineError::Invalid(error)) => Err(JobFailure::GiveUp(error)),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }
}
