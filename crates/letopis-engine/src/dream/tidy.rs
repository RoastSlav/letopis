//! The tidy module as the dream run's first module: the existing [`Tidy`]
//! service, unchanged — its own trace message stays.

use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::DreamModule;
use crate::dream::run::{DreamRun, ModuleReport};
use crate::error::EngineError;
use crate::tidy::Tidy;
use async_trait::async_trait;

/// The tidy module: one [`Tidy`] pass over the deps the dream run carries, so its model
/// calls spend the run's budget.
#[derive(Debug, Default)]
pub struct TidyModule;

impl TidyModule {
    /// A tidy module.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DreamModule for TidyModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "tidy"
    }

    /// Needs [`CALLS_WITH_REPAIR`].
    fn min_calls(&self) -> u32 {
        CALLS_WITH_REPAIR
    }

    /// Runs one nightly tidy pass. A tidy that gives up for the night (an invalid reply)
    /// is not an error — [`Tidy::tidy`] ends quietly — so the module reports `Ran`. When
    /// the pass applied something, the report line carries the counts: the
    /// morning's Overnight section reads them from the night's report.
    ///
    /// # Errors
    ///
    /// Whatever [`Tidy::tidy`] reports: a store or model outage, a broken prompt.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        match Tidy::new(ctx.deps().clone()).tidy().await? {
            Some(plan) => Ok(ModuleReport {
                detail: plan.report_line(),
            }),
            None => Ok(ModuleReport::default()),
        }
    }
}
