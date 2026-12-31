//! Resumable dreams: a dream killed by its handler timeout or a store
//! outage comes back as a retry. The night's progress is stored in kv under
//! `dream:done:<date>` — the modules that completed, with their report lines, and the
//! model calls spent — so a retry skips the completed modules and spends only the
//! budget that is left.

use crate::deps::Deps;
use crate::dream::run::{Budget, ModuleEntry, ModuleStatus};
use crate::error::EngineError;
use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use letopis_core::ids::RunId;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, PoisonError};

/// The kv key prefix of the dream progress notes.
pub const DONE_PREFIX: &str = "dream:done:";

/// What a dream run has completed so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DoneState {
    /// The completed modules' entries, in the order they ran.
    pub modules: Vec<ModuleEntry>,
    /// The model calls spent so far, including by modules that later failed.
    pub calls_used: u32,
    /// The night's run id, so a retry keeps one id for the whole night. `None` on an
    /// old note written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// The night's first start, so a retry's grader samples the outputs since the
    /// night's own start, not the retry's. `None` on an old note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Timestamp>,
}

impl DoneState {
    /// The progress key of the night of `date`.
    pub fn key(date: Date) -> String {
        format!("{DONE_PREFIX}{date}")
    }

    /// The progress recorded for `date`, `None` when nothing is there (a first attempt).
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the read fails; [`EngineError::Invalid`] when the
    /// note is not a progress note (a bug or a hand-edited kv: the night starts over).
    pub async fn load(deps: &Deps, date: Date) -> Result<Option<Self>, EngineError> {
        let Some(value) = deps.store.kv_get(&Self::key(date)).await? else {
            return Ok(None);
        };
        serde_json::from_value(value)
            .map(Some)
            .map_err(|e| EngineError::Invalid(format!("the dream progress note is not valid: {e}")))
    }

    /// Records the progress for `date`, replacing any earlier note.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the write fails.
    pub async fn save(&self, deps: &Deps, date: Date) -> Result<(), EngineError> {
        let value = serde_json::to_value(self).map_err(|e| {
            EngineError::Invalid(format!("the dream progress note is not serializable: {e}"))
        })?;
        deps.store.kv_set(&Self::key(date), &value).await?;
        Ok(())
    }

    /// Deletes the progress notes of every night but `date`, so at most the current
    /// night's note lingers.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a delete fails.
    pub async fn prune_others(deps: &Deps, date: Date) -> Result<(), EngineError> {
        let keep = Self::key(date);
        for key in deps.store.kv_keys(DONE_PREFIX).await? {
            if key != keep {
                deps.store.kv_delete(&key).await?;
            }
        }
        Ok(())
    }
}

/// Something the dream run records its progress to: after every
/// model call and before every module, so a module killed mid-run still has its calls
/// counted and a retry spends only what is truly left.
#[async_trait]
pub trait ProgressSink: Send + Sync {
    /// Writes the current progress note. A failure is logged inside, not returned: a
    /// note that cannot be written must not kill a running module.
    async fn checkpoint(&self);
}

/// The night's progress: the modules that ran and the model calls spent, kept in step
/// with the run's budget and written to `dream:done:<date>` on every checkpoint.
pub struct Progress {
    deps: Deps,
    date: Date,
    max_calls: u32,
    budget: Arc<Budget>,
    completed: Completed,
    /// The night's run id: written on every checkpoint so a retry reuses it.
    run_id: RunId,
    /// The night's first start: written on every checkpoint so a retry keeps it.
    started: Timestamp,
}

/// The completed modules of the night, behind a lock that survives a poisoned lock:
/// a `Vec` push cannot leave it half written, so a panic while holding the lock does
/// not lose the recorded modules — the entry is recorded and read anyway.
struct Completed(Mutex<Vec<ModuleEntry>>);

impl Completed {
    /// Records one module that ran.
    fn push(&self, entry: ModuleEntry) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(entry);
    }

    /// The entries recorded so far, in order.
    fn snapshot(&self) -> Vec<ModuleEntry> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Progress {
    /// Progress for the night of `date`: `completed` holds the modules already recorded
    /// (a retry's reused entries), the budget the run's remaining calls, `run_id` the
    /// night's run id and `started` the night's first start.
    #[must_use]
    pub fn new(
        deps: Deps,
        date: Date,
        max_calls: u32,
        budget: Arc<Budget>,
        completed: Vec<ModuleEntry>,
        run_id: RunId,
        started: Timestamp,
    ) -> Self {
        Self {
            deps,
            date,
            max_calls,
            budget,
            completed: Completed(Mutex::new(completed)),
            run_id,
            started,
        }
    }

    /// Records a module that ran: only `Ran` entries join the note's modules.
    pub fn record(&self, entry: &ModuleEntry) {
        if entry.status == ModuleStatus::Ran {
            self.completed.push(entry.clone());
        }
    }
}

#[async_trait]
impl ProgressSink for Progress {
    /// Writes the note: the completed modules and the calls spent (`max_calls` minus
    /// the budget's remaining — a retry's leftover budget included), and the night's
    /// run id and first start.
    async fn checkpoint(&self) {
        let modules = self.completed.snapshot();
        let note = DoneState {
            modules,
            calls_used: self.max_calls - self.budget.remaining(),
            run_id: Some(self.run_id),
            started: Some(self.started),
        };
        if let Err(e) = note.save(&self.deps, self.date).await {
            tracing::error!(error = %e, "could not record the dream progress");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Completed, ModuleEntry};
    use std::sync::Mutex;

    /// A poisoned lock keeps recording: a panic while holding the lock poisons it,
    /// and the entry pushed after is still there in the snapshot.
    #[test]
    fn a_poisoned_lock_keeps_recording() {
        let completed = Completed(Mutex::new(Vec::new()));
        // Poison the lock from a thread that panics while holding it.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _guard = completed.0.lock().unwrap();
                    panic!("poison the lock");
                })
                .join()
                .unwrap_err();
        });
        completed.push(ModuleEntry::ran("tidy", None));
        let snapshot = completed.snapshot();
        assert_eq!(snapshot.len(), 1, "the pushed entry survived the poison");
        assert_eq!(snapshot[0].name, "tidy");
    }
}
