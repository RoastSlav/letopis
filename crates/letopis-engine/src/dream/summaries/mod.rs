//! The summaries dream module: the third dream module, after tidy and
//! knowledge. For each open **project** whose children changed since its summary was last
//! refreshed, it writes an updated summary of where the project stands and applies it
//! right away: the marked section of the project's body is replaced as one logged
//! `Tidy` run, undoable as a whole, the user's own text intact. No card — the
//! refresh comes from the project's items, and a card for
//! it only went stale before the user answered.
//!
//! At most three projects a night, most-changed first; one model call per project (one
//! repair), within the dream run's budget. "Changed since" is read from the change log,
//! not `updated_at`: tidy refiles and flag changes must not
//! re-summarise the project every night.

mod build;
mod context;
mod prompt;
mod reply;

/// The project-summary prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../../prompts/project-summary.md");

pub use build::{BuildReport, CLOSE_MARKER, OPEN_MARKER, Outcome, refresh, with_summary};
pub use context::{Candidate, ProjectContext, assemble, candidates, watermark_key};
pub use prompt::SummaryPrompt;
pub use reply::{SUMMARY_CAP, SummaryError, SummaryReply, parse, validate};

use crate::deps::Deps;
use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::DreamModule;
use crate::dream::run::{Budget, DreamRun, ModuleReport};
use crate::error::EngineError;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::model::{ModelRequest, Role};

/// The summaries service: one nightly pass over `deps` — the changed projects, one model
/// call per project on the `Role::Tidy` role (the Dreaming role) with one repair
/// attempt, and the refreshed bodies it applies as logged `Tidy` runs.
pub struct Summaries {
    deps: Deps,
}

impl Summaries {
    /// A summaries pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// One summaries pass: the open projects whose children changed since their summary
    /// watermark, most-changed first, at most three ([`candidates`]);
    /// one model call per project with one repair, each at the strictest sensitivity of
    /// everything shown. A project whose request would be loosened by writing the
    /// summary into its body makes no call at all — counted skipped, the watermark moves
    /// as for every attempt. Before every project the run needs room for the call plus
    /// its repair (`CALLS_WITH_REPAIR` calls left in `budget`) and an open window
    /// (`deadline`) —  's check, per project, not once at the start. A
    /// project whose reply is still not valid after the repair waits for the next night;
    /// the others go on. Every attempt moves the project's summary
    /// watermark — applied, refused or skipped — to the time taken
    /// **before** the candidates read, so a change that lands during a
    /// model call is after the watermark and the next night still sees it.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails, [`EngineError::Model`]
    /// when a model call itself fails, [`EngineError::Invalid`] when the prompt template
    /// has no system/user separator. An invalid reply is not an error here.
    pub async fn run(
        &self,
        budget: &Budget,
        deadline: Timestamp,
    ) -> Result<BuildReport, EngineError> {
        // The watermark time, before the candidates read: a change that
        // lands during a model call is after it, so the next night still sees it.
        let watermark_at = self.deps.clock.now();
        let candidates = context::candidates(&self.deps).await?;
        let mut report = BuildReport::default();
        for candidate in candidates {
            let now = self.deps.clock.now();
            // The window and the room for the repair, checked before every project.
            if now >= deadline {
                tracing::info!("summaries: the window ended; the remaining projects wait");
                break;
            }
            if budget.remaining() < CALLS_WITH_REPAIR {
                tracing::info!("summaries: fewer than two calls left; the remaining projects wait");
                break;
            }
            let ctx = context::assemble(&self.deps, &candidate.project, now).await?;
            // before the call: when the request's level would be loosened by
            // writing the summary into the project's body, no model call — the
            // sensitive text never reaches the model for a looser body. Counted
            // skipped, and the watermark moves as for every attempt (the loop's
            // `continue` would jump over the watermark write).
            if ctx.sensitivity.stricter(ctx.project.sensitivity) != ctx.project.sensitivity {
                tracing::info!(
                    "summaries: sensitive text would land in a looser project body; the request is skipped"
                );
                report.skipped += 1;
            } else {
                let Some(summary) = self.ask(&ctx).await? else {
                    continue;
                };
                let outcome = build::refresh(&self.deps, &ctx, &summary, now).await?;
                match outcome {
                    Outcome::Applied => {
                        report.refreshed += 1;
                        // The vault catches up with the refreshed body.
                        crate::vault_export::enqueue_vault_now(&self.deps, now).await;
                    }
                    Outcome::Dropped => report.dropped += 1,
                    Outcome::Skipped => report.skipped += 1,
                }
            }
            // The watermark moves with every attempt — applied, refused or skipped —
            // so a project is never retried nightly over the same change.
            let key = context::watermark_key(candidate.project.id);
            let value = serde_json::Value::String(watermark_at.to_string());
            self.deps.store.kv_set(&key, &value).await?;
        }
        Ok(report)
    }

    /// One project's call with its repair attempt, at the context's strictest sensitivity
    /// (the repair request carries the same level). `None` when the night gives up
    /// on the project: logged, never retried — the next project still goes.
    async fn ask(&self, ctx: &ProjectContext) -> Result<Option<String>, EngineError> {
        let (system, user) = prompt::render_prompt(ctx)?;
        let mut bad_reply = String::new();
        let mut last_error = String::new();
        for attempt in 0..2 {
            let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
            let request = ModelRequest {
                // The `tidy` role is the Dreaming role: the router's chain for it
                // serves every dreaming module.
                role: Role::Tidy,
                system: system.clone(),
                user: message,
                images: Vec::new(),
                json: true,
                reasoning: true,
                sensitivity: ctx.sensitivity,
            };
            let text = self.deps.models.complete(request).await?.text;
            let parsed = match reply::parse(&text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    bad_reply = text;
                    last_error = e.to_string();
                    continue;
                }
            };
            match reply::validate(&parsed) {
                Ok(summary) => return Ok(Some(summary)),
                Err(e) => {
                    bad_reply = text;
                    last_error = e;
                }
            }
        }
        tracing::warn!(
            error = %last_error,
            "the summary reply was not valid twice; the project waits for the next night"
        );
        Ok(None)
    }
}

/// The summaries module: the dream run's third module, after tidy and knowledge.
#[derive(Debug, Default)]
pub struct SummariesModule;

impl SummariesModule {
    /// A summaries module.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DreamModule for SummariesModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "summaries"
    }

    /// Needs [`CALLS_WITH_REPAIR`].
    fn min_calls(&self) -> u32 {
        CALLS_WITH_REPAIR
    }

    /// Runs one summaries pass over the run's budget and deadline. A pass that gives up
    /// on a project (an invalid reply twice) or finds nothing is not an error —
    /// [`Summaries::run`] ends quietly — so the module reports `Ran` with its counts line.
    ///
    /// # Errors
    ///
    /// Whatever [`Summaries::run`] reports: a store or model outage, a broken prompt.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let report = Summaries::new(ctx.deps().clone())
            .run(ctx.budget(), ctx.deadline())
            .await?;
        Ok(ModuleReport {
            detail: Some(report.detail()),
        })
    }
}
