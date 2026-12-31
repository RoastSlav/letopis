//! The sim's lanes: the worker and the run counters of every kind it runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use letopis_core::job::{Job, JobKind};
use letopis_engine::deps::Deps;
use letopis_engine::worker::{JobFailure, JobHandler, Worker};

use crate::recording_chat::RecordingChat;

/// One handler's runs, counted: the sim wraps every lane handler so the end
/// summary can say which kinds ran, how often, and how often they failed or were
/// given up.
struct Counted {
    inner: Arc<dyn JobHandler>,
    runs: Arc<AtomicU32>,
    failures: Arc<AtomicU32>,
    given_up: Arc<AtomicU32>,
}

#[async_trait]
impl JobHandler for Counted {
    /// Counts the attempt, then runs the handler it wraps; the outcome is counted
    /// too (a retry is a failure, a give-up is a give-up).
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let outcome = self.inner.run(job).await;
        match &outcome {
            Err(JobFailure::Retry(_)) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
            }
            Err(JobFailure::GiveUp(_)) => {
                self.given_up.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        outcome
    }

    /// Forwards the store's give-up to the handler it wraps; the counters stay
    /// what `run` counted (the give-up hook is not a new outcome).
    async fn gave_up(&self, job: &Job, error: &str) {
        self.inner.gave_up(job, error).await;
    }
}

/// One lane's counted kind: the runs, the failures and the give-ups.
pub(super) struct LaneCount {
    /// The kind counted.
    pub kind: JobKind,
    /// How many runs.
    pub runs: Arc<AtomicU32>,
    /// How many retries.
    pub failures: Arc<AtomicU32>,
    /// How many give-ups.
    pub given_up: Arc<AtomicU32>,
}

/// One lane: the worker and the counted kinds it runs.
pub(super) struct Lane {
    /// The worker.
    pub worker: Worker,
    /// The counted kinds.
    pub counts: Vec<LaneCount>,
}

/// The first inbound id of a run over `chat`: one past the highest `sim-<n>` the
/// loaded log already carries, so inbound ids never repeat across runs on one log.
pub(super) fn first_inbound_id(chat: &RecordingChat) -> u64 {
    chat.events()
        .iter()
        .filter_map(|event| {
            let target = event.target.as_deref()?;
            target.strip_prefix("sim-")?.parse().ok()
        })
        .max()
        .unwrap_or(0)
}

/// Builds a lane over `handlers`, each wrapped so its runs are counted. The kinds
/// mirror what `serve` registers (the main lane's list and the dream lane's), so the
/// sim runs exactly what the live hub runs.
pub(super) fn lane(deps: Deps, handlers: Vec<(JobKind, Arc<dyn JobHandler>)>) -> Lane {
    let mut worker = Worker::new(deps);
    let mut counts = Vec::with_capacity(handlers.len());
    for (kind, handler) in handlers {
        let runs = Arc::new(AtomicU32::new(0));
        let failures = Arc::new(AtomicU32::new(0));
        let given_up = Arc::new(AtomicU32::new(0));
        worker.register(
            kind.clone(),
            Arc::new(Counted {
                inner: handler,
                runs: runs.clone(),
                failures: failures.clone(),
                given_up: given_up.clone(),
            }),
        );
        counts.push(LaneCount {
            kind,
            runs,
            failures,
            given_up,
        });
    }
    Lane { worker, counts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ids::JobId;

    /// A handler that records every give-up it is handed.
    #[derive(Default)]
    struct Recorder {
        calls: std::sync::Mutex<Vec<(JobId, String)>>,
    }

    impl Recorder {
        /// Every give-up so far.
        fn calls(&self) -> Vec<(JobId, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl JobHandler for Recorder {
        async fn run(&self, job: &Job) -> Result<(), JobFailure> {
            let _ = job;
            Ok(())
        }
        async fn gave_up(&self, job: &Job, error: &str) {
            self.calls.lock().unwrap().push((job.id, error.to_string()));
        }
    }

    /// `Counted` forwards the store's give-up to the handler it wraps.
    #[tokio::test]
    async fn counted_forwards_gave_up_to_the_inner_handler() {
        let inner = Arc::new(Recorder::default());
        let counted = Counted {
            inner: inner.clone(),
            runs: Arc::new(AtomicU32::new(0)),
            failures: Arc::new(AtomicU32::new(0)),
            given_up: Arc::new(AtomicU32::new(0)),
        };
        let job = Job {
            id: JobId::new(),
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            attempt: 1,
            max_attempts: 1,
            unique_key: None,
        };
        counted.gave_up(&job, "the model is down").await;
        assert_eq!(
            inner.calls(),
            vec![(job.id, "the model is down".to_string())],
            "the inner handler hears the give-up"
        );
    }
}
