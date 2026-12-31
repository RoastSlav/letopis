//! Applying a reviewed plan: `letopis apply <file> [--dry-run]`.
//!
//! The plan file is an exact, reviewed list of changes — create, update, remove, link, remove_from_collection, set_sensitivity —
//! written as JSON by the user and rehearsed, not interpreted: no model call, no guessing. The
//! file parses into one [`ChangeSet`] of a [`RunKind::User`] run, is checked and simulated
//! against the store (every id exists, nothing is removed twice, every patched item and
//! draft passes the store's field rules), shown as one plain-words line per op with the
//! current titles, and applied as a single logged, undoable run — `/undo` takes the whole
//! plan back.

mod lines;
mod plan;
mod set_sensitivity;
mod validate;

/// One plain-words line per op of a change set, with the current titles: what `letopis
/// apply` shows and what the proposal inbox shows for "If you accept:".
pub use lines::lines as change_lines;
/// The lines **and** the items and collections they name — the one list the
/// proposal's sensitivity answer reads, so it hides exactly what the lines show.
pub use lines::{Named, named_by_lines};
pub use plan::parse_plan_named;

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::{AppliedRun, ChangeSet};

/// A reviewed plan: the set to apply and the plain-words lines, one per op.
#[derive(Debug, Clone)]
pub struct Planned {
    /// The change set the plan expresses.
    pub set: ChangeSet,
    /// One line per op, in plain words with the current titles.
    pub lines: Vec<String>,
}

/// A plan applied: the run and the lines shown for it.
#[derive(Debug, Clone)]
pub struct Applied {
    /// The applied run — one run for the whole plan, so one `/undo` takes it all back.
    pub run: AppliedRun,
    /// The plain-words lines, one per op.
    pub lines: Vec<String>,
}

/// Applies a reviewed plan as one logged, undoable run.
pub struct ApplyPlan {
    deps: Deps,
}

impl ApplyPlan {
    /// A plan service over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Parses the plan text, checks it against the store — structure and ids — and builds
    /// the plain-words lines. Writes nothing: a dry run is exactly this.
    ///
    /// # Errors
    ///
    /// [`EngineError::Invalid`] when the plan breaks a rule (every rejection names the op's
    /// index); [`EngineError::Store`] when a store read fails.
    pub async fn review(&self, text: &str) -> Result<Planned, EngineError> {
        let (mut set, names) = parse_plan_named(text)?;
        validate::resolve_collections(&*self.deps.store, &mut set, &names).await?;
        self.review_set(set).await
    }

    /// Reviews a set built in code — checks and simulates it against the store, records the
    /// waits it meets, builds the plain-words lines. Writes nothing. The plan path needs
    /// [`resolve_collections`](validate::resolve_collections) for named collections; a set
    /// from code carries ids, so it goes straight here.
    ///
    /// # Errors
    ///
    /// As [`review`](Self::review).
    pub async fn review_set(&self, set: ChangeSet) -> Result<Planned, EngineError> {
        let mut set = set;
        validate::check(&*self.deps.store, &mut set).await?;
        // a set that closes an item meets the wait of every live item
        // waiting for it, in the same run — one shared helper, like every other path.
        crate::waits::record_met(&self.deps, &mut set).await?;
        let lines = lines::lines(&*self.deps.store, &set).await?;
        Ok(Planned { set, lines })
    }

    /// Applies a set built in code as one logged, undoable run — the same review, apply,
    /// vault and embed sequence [`apply`](Self::apply) follows for a plan.
    ///
    /// # Errors
    ///
    /// As [`review_set`](Self::review_set), plus [`EngineError::Store`] when the apply
    /// itself fails — atomically: nothing is written when any op fails.
    pub async fn apply_set(&self, set: ChangeSet) -> Result<Applied, EngineError> {
        let planned = self.review_set(set).await?;
        let now = self.deps.clock.now();
        let run = self.deps.store.apply(planned.set, now).await?;
        crate::vault_export::enqueue_vault_now(&self.deps, now).await;
        crate::process::enqueue_embed(&self.deps, now).await;
        Ok(Applied {
            run,
            lines: planned.lines,
        })
    }

    /// Reviews the plan, then applies the whole set as one run and queues the vault
    /// export and the embed job — the same helpers the filing path uses — so the vault
    /// and the vectors catch up. The run is logged with a before-image per change; one
    /// `/undo` undoes the whole plan.
    ///
    /// # Errors
    ///
    /// As [`review`](Self::review), plus [`EngineError::Store`] when the apply itself
    /// fails — atomically: nothing is written when any op fails.
    pub async fn apply(&self, text: &str) -> Result<Applied, EngineError> {
        let planned = self.review(text).await?;
        let now = self.deps.clock.now();
        let run = self.deps.store.apply(planned.set, now).await?;
        crate::vault_export::enqueue_vault_now(&self.deps, now).await;
        crate::process::enqueue_embed(&self.deps, now).await;
        Ok(Applied {
            run,
            lines: planned.lines,
        })
    }
}
