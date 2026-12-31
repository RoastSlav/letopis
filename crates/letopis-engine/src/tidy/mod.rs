//! The nightly tidy pass: once a night, look over what the day's
//! filing changed and fix the mess it left — wrong kinds or projects, near-duplicate
//! topics, duplicate items — and group items into collections. Everything
//! applies right away as one `RunKind::Tidy` run, logged and undoable as a whole, and the
//! run leaves a note for the next morning, which carries it with an Undo. The model sees item numbers,
//! never ids (R12), and its reply is validated data with one repair attempt (R13); a reply
//! that is still not valid gives up for the night — tidy is optional, `Retry` would be
//! wrong.

mod apply;
mod collections;
mod context;
mod prompt;
mod reply;

pub use apply::Plan;
pub use context::{ShownCollection, TidyContext};
pub use prompt::TidyPrompt;
pub use reply::{CollectionJson, DuplicateJson, MergeTopicsJson, RefileJson, TidyError, TidyReply};

use crate::deps::Deps;
use crate::error::EngineError;
use crate::morning::kv::TidyNote;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use letopis_core::change::{AppliedRun, ChangeSet, RunKind};
use letopis_core::error::StoreError;
use letopis_core::job::Job;
use letopis_core::model::{ModelRequest, Role};

/// The tidy prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../prompts/tidy.md");
/// The most detail lines the note keeps; past that, "…and N more".
const DETAIL_LINES: usize = 5;
/// Longest one chat line may be: short chat status lines are capped at 200 chars (R13).
const LINE_CAP: usize = 200;

/// The nightly tidy pass: refiles, topic merges, duplicate merges and collection
/// grouping as one `Tidy` run, applied right away, logged and undoable as a whole.
pub struct Tidy {
    deps: Deps,
}

impl Tidy {
    /// A tidy pass over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// One nightly tidy pass: gathers the context, makes one `tidy` model call, applies
    /// the valid fixes as a `Tidy` run and stores the morning's note. Nothing changed in
    /// the last 24 hours, nothing valid to apply, or no home channel: the pass ends
    /// quietly. A reply that is not valid even after the repair attempt ends the pass
    /// too — tidy is optional, the night moves on (the job completes, it is not retried).
    ///
    /// Returns the applied plan when the run went through, `None` when nothing was
    /// applied — the dream module reports the plan's counts in the night's report,
    /// the morning's Overnight section reads them from there.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails,
    /// [`EngineError::Model`] when the model call itself fails (an invalid reply is not
    /// an error here; it gives up for the night), [`EngineError::Invalid`] when the
    /// prompt template has no system/user separator.
    pub async fn tidy(&self) -> Result<Option<Plan>, EngineError> {
        let now = self.deps.clock.now();
        let ctx = context::assemble(&self.deps, now).await?;
        if ctx.items.is_empty() {
            tracing::info!("tidy: nothing changed in the last 24 hours");
            return Ok(None);
        }
        let Some(reply) = self.ask(&ctx).await? else {
            return Ok(None);
        };
        let mut plan = apply::build(
            &self.deps,
            &reply,
            &ctx.items,
            &ctx.collections,
            ctx.sensitivity,
            now,
        )
        .await?;
        if plan.ops.is_empty() {
            tracing::info!("tidy: nothing left to apply");
            return Ok(None);
        }
        let set = ChangeSet {
            run: RunKind::Tidy,
            capture: None,
            ops: std::mem::take(&mut plan.ops),
            role: None,
            model: None,
        };
        match self.deps.store.apply(set, now).await {
            Ok(run) => {
                self.trace(&plan, &run).await;
                // The vault catches up with what the tidy changed.
                crate::vault_export::enqueue_vault_now(&self.deps, now).await;
                Ok(Some(plan))
            }
            // The store refused the set: a confirmed item slipped through, a field rule
            // broke, or a row vanished mid-run. Tidy is optional — log it and complete;
            // a retry would re-run the model call for the same invalid set.
            Err(
                e @ (StoreError::NotFound(_) | StoreError::Conflict(_) | StoreError::Invalid(_)),
            ) => {
                tracing::warn!(error = %e, "the tidy run was refused; nothing was applied");
                Ok(None)
            }
            Err(e) => Err(EngineError::Store(e)),
        }
    }

    /// One `tidy` call with the strictest sensitivity of everything shown, reasoning
    /// on (the router applies the budget), and one repair attempt when the reply is not
    /// valid (R13). `None` when the reply is still not valid after the repair: the
    /// pass gives up for the night, logged.
    async fn ask(&self, ctx: &TidyContext) -> Result<Option<TidyReply>, EngineError> {
        let collection_rows: Vec<String> =
            ctx.collections.iter().map(ShownCollection::row).collect();
        let (system, user) = prompt::render_prompt(
            &ctx.items,
            &ctx.project_titles,
            &ctx.topics,
            &collection_rows,
        )?;
        let mut bad_reply = String::new();
        let mut last_error = String::new();
        for attempt in 0..2 {
            let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
            let request = ModelRequest {
                role: Role::Tidy,
                system: system.clone(),
                user: message,
                images: Vec::new(),
                json: true,
                reasoning: true,
                sensitivity: ctx.sensitivity,
            };
            let reply = self.deps.models.complete(request).await?.text;
            match reply::parse_tidy(&reply)
                .and_then(|r| reply::validate(&r, &ctx.items, &ctx.collections).map(|()| r))
            {
                Ok(reply) => return Ok(Some(reply)),
                Err(e) => {
                    bad_reply = reply;
                    last_error = e.to_string();
                }
            }
        }
        tracing::warn!(
            error = %last_error,
            "the tidy reply was not valid twice; giving up for the night"
        );
        Ok(None)
    }

    /// The note the pass leaves for the morning when it applied something: the counts
    /// line, up to [`DETAIL_LINES`] detail lines, how many more there were and the run
    /// (for the morning's Undo button), stored under `tidy:note:<local date>`. Nothing
    /// is sent to the chat at night; the morning message carries it.
    async fn trace(&self, plan: &Plan, run: &AppliedRun) {
        let mut details = plan.details.iter();
        let shown: Vec<String> = details
            .by_ref()
            .take(DETAIL_LINES)
            .map(|detail| capped_line(detail))
            .collect();
        let note = TidyNote {
            run: run.run,
            header: header(plan),
            details: shown,
            more: details.count(),
        };
        let today = self
            .deps
            .clock
            .now()
            .to_zoned_datetime(self.deps.clock.time_zone())
            .date();
        crate::morning::kv::save_tidy_note(&self.deps, today, &note).await;
    }
}

/// The counts line: only the segments that happened, joined with ` · `.
fn header(plan: &Plan) -> String {
    plan.segments().join(" · ")
}

/// One chat line cut to [`LINE_CAP`] characters, char-safely (R13).
fn capped_line(line: &str) -> String {
    crate::text::cut(line, LINE_CAP)
}

#[async_trait]
impl JobHandler for Tidy {
    /// Runs the `tidy` job: the nightly pass. The scheduler enqueues `tidy:<date>` with
    /// that unique key and skips a key the queue has seen in any state, so only one job
    /// per day exists. An invalid reply is handled inside [`tidy`](Self::tidy)
    /// (it gives up for the night); a store or model outage is a [`JobFailure::Retry`].
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        match self.tidy().await {
            Ok(_) => Ok(()),
            // A broken prompt is a bug; everything else may yet succeed.
            Err(EngineError::Invalid(error)) => Err(JobFailure::GiveUp(error)),
            Err(e) => Err(JobFailure::Retry(e.to_string())),
        }
    }
}
