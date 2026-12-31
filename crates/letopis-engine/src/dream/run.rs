//! The dream run's state: the model-call budget, the counted model wrapper, and
//! what each module reported.

use crate::deps::Deps;
use crate::dream::grades::Grade;
use crate::dream::resume::ProgressSink;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::ModelError;
use letopis_core::ids::RunId;
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::ports::Models;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// The per-run model-call budget: how many calls are left, and how many were refused.
/// Shared with the [`BudgetModels`] wrapper the run's modules call through.
#[derive(Debug)]
pub struct Budget {
    remaining: AtomicU32,
    refusals: AtomicU32,
}

impl Budget {
    /// A budget for `max_calls` model calls.
    pub fn new(max_calls: u32) -> Self {
        Self {
            remaining: AtomicU32::new(max_calls),
            refusals: AtomicU32::new(0),
        }
    }

    /// Takes one call. `false` when none is left — and the refusal is then counted,
    /// so the run can tell a budget stop from a real failure.
    pub fn take(&self) -> bool {
        let took = self
            .remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if !took {
            self.refusals.fetch_add(1, Ordering::SeqCst);
        }
        took
    }

    /// Whether a call is left.
    pub fn left(&self) -> bool {
        self.remaining.load(Ordering::SeqCst) > 0
    }

    /// How many calls are left.
    pub fn remaining(&self) -> u32 {
        self.remaining.load(Ordering::SeqCst)
    }

    /// Whether a call was refused (the budget ran out during the run).
    pub fn refused(&self) -> bool {
        self.refusals() > 0
    }

    /// How many calls were refused so far — the count a module compares before and
    /// after its own run, so an earlier module's refusal never hides a later
    /// module's error.
    pub fn refusals(&self) -> u32 {
        self.refusals.load(Ordering::SeqCst)
    }
}

/// A [`Models`] wrapper that spends the dream run's budget: a call with none left is
/// refused with [`ModelError::Call`], so a module that keeps calling stops cleanly
/// instead of running the night's budget away. With a [`ProgressSink`] it also
/// records the night's progress after every call taken: a
/// module killed mid-run still has its calls counted.
pub struct BudgetModels {
    inner: Arc<dyn Models>,
    budget: Arc<Budget>,
    progress: Option<Arc<dyn ProgressSink>>,
}

impl BudgetModels {
    /// A wrapper over `inner` that spends `budget`.
    pub fn new(inner: Arc<dyn Models>, budget: Arc<Budget>) -> Self {
        Self {
            inner,
            budget,
            progress: None,
        }
    }

    /// Records the night's progress to `progress` after every model call taken.
    #[must_use]
    pub fn with_progress(mut self, progress: Arc<dyn ProgressSink>) -> Self {
        self.progress = Some(progress);
        self
    }
}

#[async_trait]
impl Models for BudgetModels {
    /// One call, if the budget has one left; the refusal is marked on the budget. With
    /// a progress sink, the call is recorded as spent before it goes out, so a module
    /// killed mid-run still counts it.
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        if !self.budget.take() {
            return Err(ModelError::Call(
                "the dream run's model call budget is used up".into(),
            ));
        }
        if let Some(progress) = &self.progress {
            progress.checkpoint().await;
        }
        self.inner.complete(request).await
    }

    /// The state of every configured provider, as the inner models answer it.
    async fn status(&self) -> Vec<ProviderStatus> {
        self.inner.status().await
    }
}

/// What a module reports when it ran: one short line for the night's report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleReport {
    /// A short line about what the module did, `None` when it has nothing to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// How a module's night ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleStatus {
    /// It ran to the end.
    Ran,
    /// It did not start; `reason` says why (`budget`, the window ended, or the
    /// module's own `skip_reason`).
    Skipped,
    /// It started, hit the model-call budget and stopped cleanly.
    Stopped,
    /// It errored; `reason` is the error (capped).
    Failed,
}

/// One module's line in the night's report, stored as JSON for the morning notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleEntry {
    /// The module's name.
    pub name: String,
    /// How the night ended for it.
    pub status: ModuleStatus,
    /// Why it was skipped, stopped or failed; `None` when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The grades this module stored: only the grader module has any.
    /// They ride on the entry so the resume note carries them and the night's
    /// report aggregates them. Empty for every other module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grades: Vec<Grade>,
}

impl ModuleEntry {
    /// A module that ran, with its report's detail line.
    pub fn ran(name: &str, detail: Option<String>) -> Self {
        Self {
            name: name.to_string(),
            status: ModuleStatus::Ran,
            reason: detail,
            grades: Vec::new(),
        }
    }

    /// A module that did not start; `reason` is why (`budget`, the window ended, or
    /// the module's own `skip_reason`).
    pub fn skipped(name: &str, reason: &str) -> Self {
        Self {
            name: name.to_string(),
            status: ModuleStatus::Skipped,
            reason: Some(reason.to_string()),
            grades: Vec::new(),
        }
    }

    /// A module that stopped cleanly at the budget.
    pub fn stopped(name: &str) -> Self {
        Self {
            name: name.to_string(),
            status: ModuleStatus::Stopped,
            reason: Some("budget".to_string()),
            grades: Vec::new(),
        }
    }

    /// A module that errored; `error` is the message, capped by the caller.
    pub fn failed(name: &str, error: String) -> Self {
        Self {
            name: name.to_string(),
            status: ModuleStatus::Failed,
            reason: Some(error),
            grades: Vec::new(),
        }
    }
}

/// The context a dream module runs in: the run's clock time, the remaining
/// budget (model calls and the deadline), and the deps whose model calls spend that
/// budget. Collects each module's entry for the night's report.
pub struct DreamRun {
    deps: Deps,
    /// The night's run id: the modules store their proposals under it, so one night's
    /// proposals carry one id and a retry reuses the night's.
    run_id: RunId,
    /// The run's start time (rule R14): the grader's sample window begins here —
    /// outputs made before the run are not this night's.
    started: Timestamp,
    budget: Arc<Budget>,
    deadline: Timestamp,
    entries: Vec<ModuleEntry>,
    /// The grades a module recorded this night: the grader module pushes
    /// them here and the run moves them into its report entry after it finishes.
    grades: Vec<Grade>,
}

impl DreamRun {
    pub(crate) fn new(
        deps: Deps,
        run_id: RunId,
        started: Timestamp,
        deadline: Timestamp,
        budget: Arc<Budget>,
    ) -> Self {
        Self {
            deps,
            run_id,
            started,
            budget,
            deadline,
            entries: Vec::new(),
            grades: Vec::new(),
        }
    }

    /// The night's run id: the proposals the modules store this night carry it.
    #[must_use]
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    /// The run's start time (rule R14): the grader samples the outputs made since it.
    pub fn started(&self) -> Timestamp {
        self.started
    }

    /// The run's clock time now (rule R14).
    pub fn now(&self) -> Timestamp {
        self.deps.clock.now()
    }

    /// The time the run's modules should have ended by: the earlier of the start plus
    /// `max_minutes` and the quiet end (tomorrow's, when the window crosses midnight).
    /// It is checked between modules — a module that already started runs to its end —
    /// and no module starts after it.
    pub fn deadline(&self) -> Timestamp {
        self.deadline
    }

    /// Whether a module may start: a model call left and the window not over.
    pub fn budget_left(&self) -> bool {
        self.budget.left() && self.now() < self.deadline
    }

    /// Whether the window is still open: the run's clock time is before its deadline.
    /// A module that needs no model call is checked against this alone — the budget
    /// never holds it back.
    pub fn window_open(&self) -> bool {
        self.now() < self.deadline
    }

    /// How many model calls are left.
    pub fn remaining_calls(&self) -> u32 {
        self.budget.remaining()
    }

    /// The model-call budget (modules that watch it, tests).
    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// The deps for the module: model calls through them spend the run's budget.
    pub fn deps(&self) -> &Deps {
        &self.deps
    }

    /// Records grades a module produced this night: the grader module
    /// pushes its grades here, and the run moves them into that module's report
    /// entry once it finishes. Only the grader module uses this.
    pub fn push_grades(&mut self, grades: Vec<Grade>) {
        self.grades.extend(grades);
    }

    /// Takes the grades recorded so far, emptying the buffer. The run
    /// calls it after every module and moves them into that module's entry, so a
    /// module that errors cannot leak its grades into the next one's.
    pub fn take_grades(&mut self) -> Vec<Grade> {
        std::mem::take(&mut self.grades)
    }

    pub(crate) fn push(&mut self, entry: ModuleEntry) {
        self.entries.push(entry);
    }

    /// What the modules reported so far, in order.
    pub fn entries(&self) -> &[ModuleEntry] {
        &self.entries
    }
}
