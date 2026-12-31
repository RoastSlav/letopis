//! The knowledge dream module: the second dream module,
//! after tidy. One model call (plus one repair) looks at a window of recent items next to
//! related older items and proposes links, contradictions and stale items as **proposals**
//! — nothing structural changes until the user taps Accept. The module's model
//! calls spend the dream run's budget; with fewer than two calls left the run skips it
//! (`min_calls`), leaving room for the repair.

mod build;
mod context;
mod prompt;
mod reply;

pub use build::{BuildReport, Counts};
pub use context::KnowledgeContext;
pub use prompt::KnowledgePrompt;
pub use reply::{KnowledgeError, KnowledgeReply, ProposalJson, Validated};

use crate::deps::Deps;
use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::DreamModule;
use crate::dream::run::{DreamRun, ModuleReport};
use crate::error::EngineError;
use async_trait::async_trait;
use letopis_core::ids::RunId;
use letopis_core::model::{ModelRequest, Role};

/// The knowledge-dream prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../../prompts/dreaming.md");

/// Why the module did nothing: the backlog of waiting proposals is at the stop.
const BACKLOG_REASON: &str = "6 proposals wait";

/// The knowledge service: one nightly pass over `deps` — the window, one model call on
/// the `Role::Tidy` role (the Dreaming role) with one repair attempt, and the
/// proposals it stores.
pub struct Knowledge {
    deps: Deps,
    /// The night's run id, recorded on every proposal this pass stores; `None` when
    /// the pass was not part of a dream night.
    source_run: Option<RunId>,
}

impl Knowledge {
    /// A knowledge pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            source_run: None,
        }
    }

    /// Records the night's run id on the proposals this pass stores.
    #[must_use]
    pub fn with_source_run(mut self, run_id: RunId) -> Self {
        self.source_run = Some(run_id);
        self
    }

    /// One knowledge-dream pass: gathers the window of items new or updated in the last
    /// 7 days (plus their closest related items), makes one model call, and stores the
    /// valid proposals. Nothing new in the window, or a reply that is still not valid
    /// after the repair attempt: the pass ends quietly — the night moves on (the module
    /// reports `Ran`; a retry would be wrong).
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails, [`EngineError::Model`]
    /// when the model call itself fails, [`EngineError::Invalid`] when the prompt
    /// template has no system/user separator. An invalid reply is not an error here.
    pub async fn run(&self) -> Result<BuildReport, EngineError> {
        let now = self.deps.clock.now();
        let ctx = context::assemble(&self.deps, now).await?;
        if ctx.items.is_empty() {
            tracing::info!("knowledge: nothing new or changed in the last 7 days");
            return Ok(BuildReport::default());
        }
        let Some(validated) = self.ask(&ctx).await? else {
            return Ok(BuildReport::default());
        };
        build::store_all(
            &self.deps,
            &validated,
            &ctx.items,
            &ctx.window,
            now,
            self.source_run,
        )
        .await
    }

    /// One call with the strictest sensitivity of everything shown (the repair
    /// request carries the same level) and one repair attempt when the reply cannot be
    /// parsed or nothing valid is left (a single bad proposal drops,
    /// it does not trigger a repair). `None` when the night gives up: logged, never
    /// retried.
    async fn ask(
        &self,
        ctx: &context::KnowledgeContext,
    ) -> Result<Option<Vec<reply::Validated>>, EngineError> {
        let (system, user) = prompt::render_prompt(&ctx.items, &ctx.project_titles, &ctx.window)?;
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
            let (good, dropped) = reply::validate(&parsed, &ctx.items);
            if !parsed.proposals.is_empty() && good.is_empty() {
                // Nothing valid is left: this reply is worth the repair attempt.
                bad_reply = text;
                last_error = dropped.join("; ");
                continue;
            }
            for reason in &dropped {
                tracing::info!(reason, "knowledge: a proposal was dropped");
            }
            return Ok(Some(good));
        }
        tracing::warn!(
            error = %last_error,
            "the knowledge reply was not valid twice; giving up for the night"
        );
        Ok(None)
    }
}

/// The knowledge module: the dream run's second module, after tidy.
#[derive(Debug, Default)]
pub struct KnowledgeModule;

impl KnowledgeModule {
    /// A knowledge module.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DreamModule for KnowledgeModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "knowledge"
    }

    /// Needs [`CALLS_WITH_REPAIR`].
    fn min_calls(&self) -> u32 {
        CALLS_WITH_REPAIR
    }

    /// Runs one knowledge pass. A pass that gives up for the night (an invalid reply) or
    /// finds nothing is not an error — [`Knowledge::run`] ends quietly — so the module
    /// reports `Ran` with its counts line.
    ///
    /// # Errors
    ///
    /// Whatever [`Knowledge::run`] reports: a store or model outage, a broken prompt.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        // Backpressure: while the user has a backlog, the night proposes nothing —
        // and spends no model call finding more.
        if crate::proposals::waiting_count(ctx.deps()).await? >= crate::proposals::BACKLOG_STOP {
            tracing::info!("knowledge: skipped, the proposals backlog is full");
            return Ok(ModuleReport {
                detail: Some(BACKLOG_REASON.to_string()),
            });
        }
        let report = Knowledge::new(ctx.deps().clone())
            .with_source_run(ctx.run_id())
            .run()
            .await?;
        Ok(ModuleReport {
            detail: Some(report.detail()),
        })
    }
}
