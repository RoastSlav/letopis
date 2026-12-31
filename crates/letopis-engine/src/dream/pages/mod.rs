//! The pages dream module: standing pages — Letopis's own derived views.
//! The module has three phases. **Signals**: the built-in pages (the me page, person pages
//! at three items about them) are created without a proposal; every other page is proposed
//! from a signal — a cluster of open items sharing a scope, or a question the user keeps
//! asking — and the user decides through a card; a rejected scope is never proposed
//! again, and at most one page proposal goes out a night. **Refresh**: a page refreshes
//! only when something in its scope changed since its last refresh (read from the change
//! log), as a delta the model returns — untouched blocks are copied
//! unchanged — or as a full rebuild when the last refresh is over a week old. **Archive**:
//! by state, never by time — a non-built-in page whose scope has no open items left goes
//! to the archive and comes back by itself; a person page whose person is removed goes to
//! the archive too — the person is gone, merged into another), and the me page is
//! never archived automatically. Every change is a logged `page` run the change log can undo; pages
//! never change items. No page kind, name, section list or word trigger is fixed in code
//! (the user's rule): the model chooses the sections, the user accepts the pages.

mod context;
mod prompt;
mod refresh;
mod reply;
mod signals;

pub use context::{Candidate, owner_item};
pub use refresh::{ArchiveReport, RefreshReport, apply_ops};
pub use signals::{DropReason, Dropped, SignalReport};

use crate::deps::Deps;
use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::DreamModule;
use crate::dream::run::{Budget, DreamRun, ModuleReport};
use crate::error::EngineError;
use crate::text::plural_s;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::ids::RunId;

/// The pages prompts (ARCHITECTURE.md §7): the phrasing, the full build, the delta edit.
const QUESTION_TEMPLATE: &str = include_str!("../../../prompts/page-question.md");
const BUILD_TEMPLATE: &str = include_str!("../../../prompts/page-build.md");
const REFRESH_TEMPLATE: &str = include_str!("../../../prompts/page-refresh.md");

/// Tonight's page candidates, best first (most items first, the scope key breaking ties):
/// what the signals phase would pick between, read-only and with no model call. `letopis
/// preview pages` prints it.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn tonight_candidates(
    deps: &Deps,
    now: Timestamp,
) -> Result<Vec<Candidate>, EngineError> {
    signals::tonight_candidates(deps, now).await
}

/// The candidates tonight's screening dropped, with the reason each was dropped, in the
/// order they came: read-only, no model call. `letopis preview pages` prints them.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn dropped_candidates(deps: &Deps, now: Timestamp) -> Result<Vec<Dropped>, EngineError> {
    signals::dropped_candidates(deps, now).await
}

/// The pages service: one nightly pass over `deps` — the signals, the refreshes, the
/// archive. Model calls spend the dream run's budget.
pub struct Pages {
    deps: Deps,
    /// The night's run id, recorded on the page proposal this pass makes; `None` when
    /// the pass was not part of a dream night.
    source_run: Option<RunId>,
}

impl Pages {
    /// A pages pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            source_run: None,
        }
    }

    /// Records the night's run id on the page proposal this pass makes.
    #[must_use]
    pub fn with_source_run(mut self, run_id: RunId) -> Self {
        self.source_run = Some(run_id);
        self
    }

    /// One pages pass: the signals phase (the built-in pages, at most one proposal), the
    /// refresh phase (the changed pages, most-changed first), the archive phase (by
    /// state). A pass that gives up on a page (an invalid reply twice) or finds nothing is
    /// not an error — the module reports `Ran` with its counts line.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure, [`EngineError::Model`] when a model
    /// call itself fails, [`EngineError::Invalid`] when a prompt template is broken.
    pub async fn run(
        &self,
        budget: &Budget,
        deadline: Timestamp,
    ) -> Result<BuildReport, EngineError> {
        let now = self.deps.clock.now();
        let mut report = BuildReport::default();
        // The signals phase: the built-in pages and at most one proposal. Its one call
        // (plus repair) phrases the question; the run's budget guards it like the rest.
        let sig = signals::signals(&self.deps, now, self.source_run).await?;
        report.me_page_created = sig.me_page_created;
        report.persons_created = sig.persons_created;
        report.proposed = sig.proposed;
        report.already = sig.already;
        // The refresh phase: the changed pages, most-changed first, within the budget.
        let refreshed = refresh::refresh(&self.deps, now, budget, deadline).await?;
        report.refreshed = refreshed.refreshed;
        report.unchanged = refreshed.unchanged;
        report.gave_up = refreshed.gave_up;
        report.failed = refreshed.failed;
        report.skipped = refreshed.skipped;
        // The archive phase: by state, never by time.
        let archived = refresh::archive(&self.deps, now).await?;
        report.archived = archived.archived;
        report.archived_questions = archived.archived_questions;
        report.unarchived = archived.unarchived;
        report.skipped += archived.skipped;
        Ok(report)
    }
}

/// What the pages pass did tonight, for the morning line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// The me page was created (the first night).
    pub me_page_created: bool,
    /// Person pages created without a proposal.
    pub persons_created: usize,
    /// A page proposal went out.
    pub proposed: bool,
    /// A proposal was already live for the best candidate.
    pub already: usize,
    /// Pages refreshed (delta or rebuild).
    pub refreshed: usize,
    /// Pages already current: a valid reply with no ops moved the refresh time and
    /// changed nothing.
    pub unchanged: usize,
    /// Pages whose model reply was not valid twice.
    pub gave_up: usize,
    /// Pages whose refresh failed outright (a store or model failure): the night went
    /// on without them.
    pub failed: usize,
    /// Pages that moved under the model call (a retraction, an undo) and were skipped
    /// tonight rather than written stale.
    pub skipped: usize,
    /// Pages archived (a non-built-in page whose scope went quiet).
    pub archived: usize,
    /// The questions of the archived pages, for the morning line.
    pub archived_questions: Vec<String>,
    /// Pages unarchived (a new open item entered their scope).
    pub unarchived: usize,
}

impl BuildReport {
    /// The report's detail line: what the night did, in the morning's words. The archived
    /// pages are named ("archived the 'flat move' page"). `None` on an empty night — the
    /// module has nothing to say, like the tidy module's report line.
    #[must_use]
    pub fn detail(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.me_page_created {
            parts.push("the me page".to_string());
        }
        if self.persons_created > 0 {
            parts.push(format!(
                "{} person page{}",
                self.persons_created,
                plural_s(self.persons_created)
            ));
        }
        if self.proposed {
            parts.push("proposed 1 page".to_string());
        }
        if self.refreshed > 0 {
            parts.push(format!(
                "refreshed {} page{}",
                self.refreshed,
                plural_s(self.refreshed)
            ));
        }
        match self.archived_questions.len() {
            0 => {}
            1 => parts.push(format!(
                "archived the '{}' page",
                self.archived_questions[0]
            )),
            n => parts.push(format!("archived {n} page{}", plural_s(n))),
        }
        if self.unarchived > 0 {
            parts.push(format!(
                "unarchived {} page{}",
                self.unarchived,
                plural_s(self.unarchived)
            ));
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join(", "))
    }
}

/// The pages module: a dream module like the others, after tidy, knowledge and
/// summaries.
#[derive(Debug, Default)]
pub struct PagesModule;

impl PagesModule {
    /// A pages module.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DreamModule for PagesModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "pages"
    }

    /// Needs [`CALLS_WITH_REPAIR`].
    fn min_calls(&self) -> u32 {
        CALLS_WITH_REPAIR
    }

    /// Runs one pages pass over the run's budget and deadline.
    ///
    /// # Errors
    ///
    /// Whatever [`Pages::run`] reports: a store or model outage, a broken prompt.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let report = Pages::new(ctx.deps().clone())
            .with_source_run(ctx.run_id())
            .run(ctx.budget(), ctx.deadline())
            .await?;
        Ok(ModuleReport {
            detail: report.detail(),
        })
    }
}
