//! The Dreaming sample grader: the last dream module. It picks
//! up to 5 of last night's Dreaming outputs — the tidy merges/refiles from the
//! change log and the new proposals — whose evidence is **all Normal**, asks a
//! stronger cloud model (the new [`Role::Grader`](letopis_core::model::Role::Grader),
//! config `[roles.grader]`) to grade each 1–5 with a one-line reason, and stores
//! the grades as **weak evidence** in the night's report. Never Sensitive: the
//! sample keeps Sensitive outputs out and the router refuses a Sensitive
//! grader request anyway. The grades flag doubt for the morning notes — shown only
//! when the average is below 3 — and never approve or undo anything.
//!
//! Budget: a background role, so it stops at the reserve in hard-cap mode;
//! one call for all sampled items (a batch), one repair. No local
//! fallback is needed: with `[roles.grader]` unset the module skips itself with a
//! reason, and the hub leaves it out altogether.

mod prompt;
mod reply;
mod sample;

pub use prompt::GraderPrompt;
pub use reply::{GraderError, GraderReply, parse, validate};
pub use sample::{SAMPLE_SIZE, Sampled, sample};

use crate::deps::Deps;
use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::DreamModule;
use crate::dream::grades::{Grade, doubtful};
use crate::dream::run::{DreamRun, ModuleReport};
use crate::error::EngineError;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::item::Sensitivity;
use letopis_core::model::{ModelRequest, Role};

/// The reason an unconfigured grader skips with: no `[roles.grader]`.
pub const NOT_CONFIGURED: &str = "no grader model configured";

/// The grader prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../../prompts/grader.md");

/// The grading service: one nightly pass over `deps` — the sample of last night's
/// all-Normal outputs, one model call (plus one repair) on the `Role::Grader` role
/// at Normal sensitivity, and the grades it returns.
pub struct Grader {
    deps: Deps,
}

impl Grader {
    /// A grading pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// One grading pass over the outputs made since `since` — the dream run's own
    /// start; last night's outputs, made after the
    /// *previous* run's start, are not this night's): sample them, ask the grader
    /// model to grade them in one batch, and return the valid grades. Nothing
    /// sampled, or a reply that is still not valid after the repair attempt: the
    /// pass ends quietly — the night moves on (the module reports `Ran`; a retry
    /// would be wrong).
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read fails, [`EngineError::Model`] when
    /// the model call itself fails, [`EngineError::Invalid`] when the prompt
    /// template has no system/user separator. An invalid reply is not an error here.
    pub async fn run(&self, since: Timestamp) -> Result<Vec<Grade>, EngineError> {
        let now = self.deps.clock.now();
        let sampled = sample::sample(&self.deps, now, since).await?;
        if sampled.is_empty() {
            tracing::info!("grader: nothing to grade last night");
            return Ok(Vec::new());
        }
        self.ask(&sampled)
            .await
            .map(|grades| grades.unwrap_or_default())
    }

    /// One call with the strictest sensitivity of everything shown — Normal by
    /// construction, the sample being all-Normal, and the router refusing a
    /// Sensitive grader request anyway — and one repair attempt when the
    /// reply cannot be parsed or nothing valid is left. `None` when the night gives
    /// up: logged, never retried.
    async fn ask(&self, sampled: &[Sampled]) -> Result<Option<Vec<Grade>>, EngineError> {
        let (system, user) = prompt::render_prompt(sampled)?;
        let mut bad_reply = String::new();
        let mut last_error = String::new();
        for attempt in 0..2 {
            let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
            let request = ModelRequest {
                role: Role::Grader,
                system: system.clone(),
                user: message,
                images: Vec::new(),
                json: true,
                reasoning: true,
                // Normal by construction: the sample is all-Normal, and the router
                // refuses a Sensitive grader request.
                sensitivity: Sensitivity::Normal,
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
            let (good, dropped) = reply::validate(&parsed, sampled);
            if good.is_empty() {
                // Nothing valid is left: this reply is worth the repair attempt.
                bad_reply = text;
                last_error = if dropped.is_empty() {
                    "the reply graded nothing".to_string()
                } else {
                    dropped.join("; ")
                };
                continue;
            }
            for reason in &dropped {
                tracing::info!(reason, "grader: a grade was dropped");
            }
            return Ok(Some(good));
        }
        tracing::warn!(
            error = %last_error,
            "the grader reply was not valid twice; giving up for the night"
        );
        Ok(None)
    }
}

/// The grader module: the dream run's last module.
#[derive(Debug)]
pub struct GraderModule {
    /// Whether a grader model is configured (`[roles.grader]` non-empty). When it
    /// is not, the module skips itself with [`NOT_CONFIGURED`]: no local fallback
    /// is needed, and the hub leaves an unconfigured grader out altogether so the
    /// night's watermark is never held.
    configured: bool,
}

impl GraderModule {
    /// A grader module: `configured` is whether `[roles.grader]` lists providers.
    pub fn new(configured: bool) -> Self {
        Self { configured }
    }
}

#[async_trait]
impl DreamModule for GraderModule {
    /// The module's name in the report.
    fn name(&self) -> &'static str {
        "grader"
    }

    /// Skips itself when no grader model is configured: the run records
    /// the skip with the reason and the night goes on. The hub leaves an
    /// unconfigured grader out altogether; this is the belt to those braces.
    fn skip_reason(&self) -> Option<&'static str> {
        (!self.configured).then_some(NOT_CONFIGURED)
    }

    /// Needs [`CALLS_WITH_REPAIR`].
    fn min_calls(&self) -> u32 {
        CALLS_WITH_REPAIR
    }

    /// Advisory: the grades are weak evidence for the morning notes,
    /// so a grader that is skipped, stopped or failed never holds the night — the
    /// watermark moves and the proposal cards go out anyway.
    fn advisory(&self) -> bool {
        true
    }

    /// Runs one grading pass. A pass that gives up for the night (an invalid reply)
    /// or finds nothing is not an error — [`Grader::run`] ends quietly — so the
    /// module reports `Ran` with its line. The grades it stored ride the run's
    /// accumulator into the night's report (weak evidence).
    ///
    /// # Errors
    ///
    /// Whatever [`Grader::run`] reports: a store or model outage, a broken prompt.
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let grades = Grader::new(ctx.deps().clone()).run(ctx.started()).await?;
        let detail = if grades.is_empty() {
            "grader: no grades".to_string()
        } else {
            format!("graded {} ({} doubtful)", grades.len(), doubtful(&grades))
        };
        ctx.push_grades(grades);
        Ok(ModuleReport {
            detail: Some(detail),
        })
    }
}
