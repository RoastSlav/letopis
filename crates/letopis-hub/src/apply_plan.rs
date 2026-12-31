//! The `letopis apply` bridge: the binary may not depend on the engine directly
//! (R1), so the plan service travels through here, like the intake types.

use letopis_core::ids::RunId;
use letopis_engine::deps::Deps;
use letopis_engine::error::EngineError;

/// The outcome of one `letopis apply`: the plain-words lines, one per op, and the run id
/// when the plan was applied.
pub struct Outcome {
    /// One line per op, in plain words with the current titles.
    pub lines: Vec<String>,
    /// The applied run, `None` for a dry run.
    pub run: Option<RunId>,
}

/// Reviews the plan text against `deps` and, unless `dry_run`, applies the whole set as
/// one logged, undoable run and queues the vault export and the embed job.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the plan breaks a rule (every rejection names the op's
/// index); [`EngineError::Store`] when a store read or write fails.
pub async fn run(deps: &Deps, text: &str, dry_run: bool) -> Result<Outcome, EngineError> {
    let plan = letopis_engine::apply_plan::ApplyPlan::new(deps.clone());
    if dry_run {
        Ok(Outcome {
            lines: plan.review(text).await?.lines,
            run: None,
        })
    } else {
        let applied = plan.apply(text).await?;
        Ok(Outcome {
            lines: applied.lines,
            run: Some(applied.run.run),
        })
    }
}
