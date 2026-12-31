//! The job worker: claims jobs of the registered kinds, runs their handler under a timeout,
//! and completes or retries with back-off (ARCHITECTURE.md §5).

use crate::deps::Deps;
use crate::error::EngineError;
use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::job::{Job, JobKind};
use std::collections::HashMap;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Runs one kind of job.
#[async_trait]
pub trait JobHandler: Send + Sync {
    /// Runs the job. `Ok` completes it; the failure says whether it should come back.
    async fn run(&self, job: &Job) -> Result<(), JobFailure>;

    /// The store gave the job up: this was its last attempt and the queue will
    /// not run it again. Called after the store's `fail` succeeded, only for a
    /// `Retry` that used up the attempts — never for `GiveUp` (the handler
    /// decided and has already acted) or `Wait`. The default does nothing.
    async fn gave_up(&self, _job: &Job, _error: &str) {}
}

/// What a handler decided when it could not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobFailure {
    /// Try again later with back-off; the store gives up after `max_attempts`.
    Retry(String),
    /// Do not try again.
    GiveUp(String),
    /// Wait until `run_at` and run again — **without** burning an attempt: the monthly budget refused the call, so the job
    /// comes back when the budget may have changed; it is never given up for
    /// the budget.
    Wait(Timestamp),
}

/// What running a job ended in, before the store write.
enum Outcome {
    Done,
    Retry(String),
    GiveUp(String),
    Wait(Timestamp),
}

/// The lease a claimed job holds: long enough for a slow handler, short enough that a dead
/// worker's job comes back.
const LEASE: SignedDuration = SignedDuration::from_mins(10);
/// The handler timeout: under the lease, so a timed-out job is never run twice at once.
const TIMEOUT: Duration = Duration::from_secs(9 * 60);
/// The margin the lease keeps above the handler timeout: a
/// timed-out job is retried, and its lease must still cover a handler that runs to its
/// end — otherwise a second hub would claim a job whose handler may still be running.
/// The defaults keep exactly this margin (10 min lease, 9 min timeout).
const LEASE_MARGIN: SignedDuration = SignedDuration::from_mins(1);
/// How long the worker sleeps when no job is due.
const IDLE_SLEEP: Duration = Duration::from_secs(2);
/// The retry back-off base: `BACKOFF_BASE_SECS × attempt²`.
const BACKOFF_BASE_SECS: u64 = 30;

/// Claims jobs of the registered kinds and runs them.
pub struct Worker {
    deps: Deps,
    handlers: HashMap<JobKind, Arc<dyn JobHandler>>,
    lease: SignedDuration,
    timeout: Duration,
    /// The kinds of jobs running right now, for the restart's log line: pushed after
    /// a claim, cleared when the run ends — including when the run is dropped
    /// mid-handler, so a drained lane never leaves a stale kind behind.
    running: Arc<Mutex<Vec<JobKind>>>,
}

impl Worker {
    /// A worker over `deps`, with no handlers yet. Lease 10 min, timeout 9 min.
    pub fn new(deps: Deps) -> Self {
        Self {
            deps,
            handlers: HashMap::new(),
            lease: LEASE,
            timeout: TIMEOUT,
            running: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Sets the handler timeout: how long one job's handler may run before it is
    /// treated as a retry. The dream lane sets it from `max_minutes`;
    /// tests use it for slow handlers. The lease keeps [`LEASE_MARGIN`] above the
    /// timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self.keep_lease_above_timeout();
        self
    }

    /// Sets the job lease: how long a claimed job stays claimed. A lease at or below
    /// the handler timeout would let a second hub claim a job whose handler may still
    /// run, so the builder refuses the combination and keeps the lease
    /// [`LEASE_MARGIN`] above the timeout. The dream lane sets
    /// it to its timeout plus five minutes.
    pub fn with_lease(mut self, lease: SignedDuration) -> Self {
        self.lease = lease;
        self.keep_lease_above_timeout();
        self
    }

    /// The worker's job lease.
    #[must_use]
    pub fn lease(&self) -> SignedDuration {
        self.lease
    }

    /// The worker's handler timeout.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The kinds of jobs this worker is running right now, for the restart's log line:
    /// empty when idle, one kind while a job runs, and never a stale kind after a run
    /// ends or is dropped. No payload, never an owner value.
    #[must_use]
    pub fn running_kinds(&self) -> Vec<JobKind> {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Raises the lease above the timeout when the combination would break the
    /// worker's rule: a timed-out job must not be claimable again before its handler
    /// would have been stopped.
    fn keep_lease_above_timeout(&mut self) {
        let timeout =
            SignedDuration::from_secs(i64::try_from(self.timeout.as_secs()).unwrap_or(i64::MAX));
        let needed = timeout + LEASE_MARGIN;
        if self.lease < needed {
            tracing::warn!(
                lease = self.lease.as_secs(),
                timeout = self.timeout.as_secs(),
                "a lease at or below the handler timeout is unsafe; raising it above the timeout"
            );
            self.lease = needed;
        }
    }

    /// The handler that runs jobs of `kind`, replacing any earlier one.
    pub fn register(&mut self, kind: JobKind, handler: Arc<dyn JobHandler>) {
        self.handlers.insert(kind, handler);
    }

    /// The kinds of jobs this worker runs, sorted by name (the
    /// serve-level test checks the lanes stay disjoint — no kind on two
    /// workers, none missing).
    #[must_use]
    pub fn kinds(&self) -> Vec<JobKind> {
        let mut kinds: Vec<JobKind> = self.handlers.keys().cloned().collect();
        kinds.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        kinds
    }

    /// Claims and runs at most one due job of a registered kind. Returns whether it ran one.
    ///
    /// `Ok` completes the job; `Retry` or a timeout reschedules it at `now + 30 s × attempt²`
    /// (the store gives up after `max_attempts`; when that happens, the handler's
    /// [`gave_up`](JobHandler::gave_up) is called after the store write succeeded); `GiveUp`
    /// ends it.
    ///
    /// # Errors
    ///
    /// Store errors from claiming, completing or failing.
    pub async fn run_once(&self) -> Result<bool, EngineError> {
        let kinds: Vec<JobKind> = self.handlers.keys().cloned().collect();
        let now = self.deps.clock.now();
        let Some(job) = self.deps.store.claim(&kinds, now, self.lease).await? else {
            return Ok(false);
        };
        // The kind of the running job, for the restart's log line: pushed after the
        // claim, and the guard clears it when this run ends — including when the run
        // is dropped mid-handler.
        if let Ok(mut kinds) = self.running.lock() {
            kinds.push(job.kind.clone());
        }
        let _running_kind = RunningKind {
            kinds: self.running.clone(),
            kind: job.kind.clone(),
        };
        let started = Instant::now();
        let outcome = self.run_handler(&job).await;
        let duration_ms = started.elapsed().as_millis();
        match outcome {
            Outcome::Done => {
                self.deps
                    .store
                    .complete(job.id, self.deps.clock.now())
                    .await?;
                tracing::info!(
                    kind = %job.kind, job = %job.id, attempt = job.attempt, duration_ms,
                    "job completed"
                );
            }
            Outcome::Retry(error) => {
                let now = self.deps.clock.now();
                let retry_at = retry_at(now, job.attempt);
                self.deps
                    .store
                    .fail(job.id, &error, now, Some(retry_at))
                    .await?;
                tracing::warn!(
                    kind = %job.kind, job = %job.id, attempt = job.attempt, duration_ms,
                    error, retry_at = %retry_at, "job will retry"
                );
                // The store gives the job up when its attempts are used up: the
                // handler hears it here and only here — a `GiveUp` is the
                // handler's own decision (it has already acted) and a `Wait`
                // burns no attempt. A failed `fail` above returns before this.
                // The call runs under the same timeout as the run, so a hung
                // chat send cannot block the lane: on timeout, log and go on.
                if job.attempt >= job.max_attempts
                    && let Some(handler) = self.handlers.get(&job.kind)
                {
                    match tokio::time::timeout(self.timeout, handler.gave_up(&job, &error)).await {
                        Ok(()) => {}
                        Err(_) => tracing::warn!(
                            kind = %job.kind, job = %job.id,
                            "the handler's gave_up timed out; the lane goes on"
                        ),
                    }
                }
            }
            Outcome::GiveUp(error) => {
                let now = self.deps.clock.now();
                self.deps.store.fail(job.id, &error, now, None).await?;
                tracing::error!(
                    kind = %job.kind, job = %job.id, attempt = job.attempt, duration_ms,
                    error, "job given up"
                );
            }
            Outcome::Wait(run_at) => {
                // The job waits for the monthly budget — rescheduled
                // at `run_at` with its attempt count untouched, so it is never given
                // up for the budget (captures wait in the queue).
                self.deps.store.reschedule(job.id, run_at).await?;
                tracing::info!(
                    kind = %job.kind, job = %job.id, attempt = job.attempt, duration_ms,
                    run_at = %run_at, "job will wait and retry without burning an attempt"
                );
            }
        }
        Ok(true)
    }

    /// Loops [`run_once`](Self::run_once) until `shutdown` resolves, sleeping 2 s when no job
    /// was due. A store error from `run_once` is logged and the loop goes on, so a transient
    /// outage does not stop the worker; `run` returns `Ok(())` only on shutdown.
    pub async fn run(&self, shutdown: impl Future<Output = ()>) -> Result<(), EngineError> {
        // One loop: `run` is `run_draining` with a dropped sender, which means
        // "never drain" — the wake arm disables itself and the loop is `run`'s.
        let (never, rx) = watch::channel(false);
        drop(never);
        self.run_draining(shutdown, rx).await
    }

    /// Like [`run`](Self::run), but with a drain flag: once `drain` is `true`, the worker
    /// claims no new job and returns `Ok(())` as soon as no handler is running. A handler
    /// already running is never interrupted — it finishes and completes under the usual
    /// timeout, and the loop only sees the flag after it returns (racing `run_once` against
    /// the flag would drop a claim and leave the job leased until its lease runs out). The
    /// idle sleep wakes on the flag's change, so a restart does not wait out the sleep; a
    /// dropped sender means "never drain", and its arm disables itself instead of spinning.
    ///
    /// # Errors
    ///
    /// Store errors, as in [`run`](Self::run).
    pub async fn run_draining(
        &self,
        shutdown: impl Future<Output = ()>,
        drain: watch::Receiver<bool>,
    ) -> Result<(), EngineError> {
        tokio::pin!(shutdown);
        let mut drain = drain;
        loop {
            // The flag is checked before every claim: nothing new is claimed while draining.
            if *drain.borrow() {
                return Ok(());
            }
            tokio::select! {
                () = shutdown.as_mut() => return Ok(()),
                ran = self.run_once() => {
                    let rest = match ran {
                        Ok(true) => None,
                        Ok(false) => Some(IDLE_SLEEP),
                        Err(e) => {
                            tracing::error!(error = %e, "worker: run_once failed");
                            Some(IDLE_SLEEP)
                        }
                    };
                    if let Some(rest) = rest {
                        tokio::select! {
                            () = shutdown.as_mut() => return Ok(()),
                            () = tokio::time::sleep(rest) => {}
                            // A dropped sender fails the pattern, which disables this arm:
                            // the sleep then runs as in `run`, no spin.
                            Ok(_) = drain.wait_for(|d| *d) => return Ok(()),
                        }
                    }
                }
            }
        }
    }

    /// Runs the job's handler under the timeout, mapping its answer to an [`Outcome`].
    async fn run_handler(&self, job: &Job) -> Outcome {
        let Some(handler) = self.handlers.get(&job.kind) else {
            // The claim only returns registered kinds; nothing can reach this.
            return Outcome::GiveUp("no handler registered".to_string());
        };
        match tokio::time::timeout(self.timeout, handler.run(job)).await {
            Ok(Ok(())) => Outcome::Done,
            Ok(Err(JobFailure::Retry(error))) => Outcome::Retry(error),
            Ok(Err(JobFailure::GiveUp(error))) => Outcome::GiveUp(error),
            Ok(Err(JobFailure::Wait(run_at))) => Outcome::Wait(run_at),
            Err(_) => Outcome::Retry(format!("timed out after {}s", self.timeout.as_secs())),
        }
    }
}

/// Clears one running kind when it is dropped: the run ended, or the run's future was
/// dropped mid-handler. The lock is only for the log line, so a poisoned lock is
/// skipped, not reported.
struct RunningKind {
    kinds: Arc<Mutex<Vec<JobKind>>>,
    kind: JobKind,
}

impl Drop for RunningKind {
    fn drop(&mut self) {
        if let Ok(mut kinds) = self.kinds.lock()
            && let Some(at) = kinds.iter().position(|k| *k == self.kind)
        {
            kinds.remove(at);
        }
    }
}

/// `now + BACKOFF_BASE_SECS × attempt²`. Absurdly large attempts saturate to `now` rather
/// than overflow; in practice the queue gives up long before.
fn retry_at(now: Timestamp, attempt: u32) -> Timestamp {
    let attempt = u64::from(attempt);
    let Some(delay) = attempt
        .checked_mul(attempt)
        .and_then(|sq| BACKOFF_BASE_SECS.checked_mul(sq))
        .and_then(|secs| i64::try_from(secs).ok())
        .map(SignedDuration::from_secs)
    else {
        return now;
    };
    now.checked_add(delay).unwrap_or(now)
}

/// The date in a job's unique key `<prefix>:<date>` (the scheduler enqueues
/// `dream:<date>`, `morning:<date>`, `proposals:<date>`). `None` for a job without a
/// key or an unparsable date; the caller falls back to the clock.
pub(crate) fn key_date(job: &Job, prefix: &str) -> Option<Date> {
    let key = job.unique_key.as_deref()?;
    Date::from_str(key.strip_prefix(prefix)?).ok()
}
