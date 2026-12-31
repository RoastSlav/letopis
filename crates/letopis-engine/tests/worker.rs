//! The job worker against the in-memory store and a fake clock.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use jiff::SignedDuration;
use letopis_core::error::StoreError;
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::ports::{Clock, JobQueue};
use letopis_engine::deps::Deps;
use letopis_engine::worker::{JobFailure, JobHandler, Worker};
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// Deps over a fresh store and clock.
fn deps(store: Arc<MemoryStore>, clock: Arc<FakeClock>) -> Deps {
    Deps {
        store,
        files: Arc::new(common::EmptyFileStore),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(common::EmptyTranscriber),
        fetcher: Arc::new(common::EmptyPageFetcher),
        clock,
        chat: Arc::new(common::fakes::RefusingChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    }
}

/// Enqueues one `tidy` job, runnable now, with `max_attempts` attempts.
async fn enqueue_tidy(store: &MemoryStore, clock: &FakeClock, max_attempts: u32) {
    store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            run_at: clock.now(),
            unique_key: None,
            max_attempts,
        })
        .await
        .unwrap();
}

/// Counts runs and answers with a fixed outcome on `fail_on_attempt`, `Ok` otherwise.
struct Scripted {
    runs: AtomicUsize,
    fail_on_attempt: Option<u32>,
    outcome: Option<JobFailure>,
}

impl Scripted {
    fn ok() -> Self {
        Self {
            runs: AtomicUsize::new(0),
            fail_on_attempt: None,
            outcome: None,
        }
    }
    fn failing(outcome: JobFailure, attempt: u32) -> Self {
        Self {
            runs: AtomicUsize::new(0),
            fail_on_attempt: Some(attempt),
            outcome: Some(outcome),
        }
    }
    fn count(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl JobHandler for Scripted {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if self.fail_on_attempt == Some(job.attempt) {
            return Err(self
                .outcome
                .clone()
                .expect("an outcome is set when fail_on_attempt is"));
        }
        Ok(())
    }
}

/// A handler that returns `Wait` (an hour out) for its first `waits` runs, then
/// succeeds — it drives the real worker loop through many budget waits
/// Each Wait must not burn an attempt, so the job is
/// claimable every time and is never stranded.
struct WaitThenOk {
    runs: AtomicUsize,
    waits: usize,
    clock: Arc<FakeClock>,
}

impl WaitThenOk {
    fn new(waits: usize, clock: Arc<FakeClock>) -> Self {
        Self {
            runs: AtomicUsize::new(0),
            waits,
            clock,
        }
    }
    fn count(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl JobHandler for WaitThenOk {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        let n = self.runs.fetch_add(1, Ordering::SeqCst);
        if n < self.waits {
            let wait_at = self
                .clock
                .now()
                .checked_add(SignedDuration::from_hours(1))
                .unwrap();
            Err(JobFailure::Wait(wait_at))
        } else {
            Ok(())
        }
    }
}

/// A handler that takes longer than the test's timeout.
struct Slow(AtomicUsize);

#[async_trait]
impl JobHandler for Slow {
    async fn run(&self, _: &Job) -> Result<(), JobFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(())
    }
}

/// A registered handler runs, the job completes, and nothing is left due.
#[tokio::test]
async fn registered_handler_runs_and_completes() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Scripted::ok());
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;

    assert!(worker.run_once().await.unwrap(), "ran the job");
    assert_eq!(handler.count(), 1);
    assert!(!worker.run_once().await.unwrap(), "the job completed");
}

/// `Retry` reschedules 30 s out; past that it runs again with attempt 2.
#[tokio::test]
async fn retry_comes_back_after_thirty_seconds() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Scripted::failing(
        JobFailure::Retry("model down".to_string()),
        1,
    ));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;

    assert!(worker.run_once().await.unwrap());
    assert_eq!(handler.count(), 1);
    assert!(
        !worker.run_once().await.unwrap(),
        "not due until 30 s later"
    );

    clock.advance(SignedDuration::from_secs(31));
    assert!(worker.run_once().await.unwrap(), "due again");
    assert_eq!(handler.count(), 2);
    assert!(!worker.run_once().await.unwrap(), "then completed");
}

/// A handler that returns `Wait` `max_attempts + 3` times
/// and then succeeds — the job completes through the real worker loop, and its
/// attempt count never reaches the limit. Each Wait undoes the claim's increment,
/// so the job is claimable every time; the old `claim` filter `attempts <
/// max_attempts` would have stranded it for good once the waits reached the limit.
#[tokio::test]
async fn a_waiting_handler_is_not_stranded() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let max_attempts: u32 = 3;
    let waits = max_attempts as usize + 3;
    let handler = Arc::new(WaitThenOk::new(waits, clock.clone()));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, max_attempts).await;

    // Each run waits an hour out, so the job is not due until the clock moves an
    // hour on; it runs `waits` times waiting, then succeeds.
    for run in 0..waits {
        assert!(worker.run_once().await.unwrap(), "run {run} ran the job");
        assert!(
            !worker.run_once().await.unwrap(),
            "run {run}: not due until the wait is over"
        );
        clock.advance(SignedDuration::from_hours(1));
    }

    // The (waits + 1)-th run succeeds: the job completes, never stranded.
    assert!(
        worker.run_once().await.unwrap(),
        "the job ran and succeeded"
    );
    assert_eq!(handler.count(), waits + 1, "waited then succeeded");
    assert!(!worker.run_once().await.unwrap(), "the job completed");
}

/// `GiveUp` ends the job for good.
#[tokio::test]
async fn give_up_is_never_claimed_again() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Scripted::failing(
        JobFailure::GiveUp("bad payload".to_string()),
        1,
    ));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 5).await;

    assert!(worker.run_once().await.unwrap());
    clock.advance(SignedDuration::from_hours(1));
    assert!(!worker.run_once().await.unwrap());
    assert!(!worker.run_once().await.unwrap());
    assert_eq!(handler.count(), 1, "ran exactly once");
}

/// The worker stamps a failure at the clock's now, not at the job's `run_at`: a job whose `run_at` is two hours before the clock, failed for
/// good — the handler gives up, or its retries are used up — lands in the failures
/// of the last hour stamped at the instant the failure was observed. A stamp at the
/// old `run_at` would fall out of that window and fail these asserts.
#[tokio::test]
async fn a_failure_of_an_old_job_is_stamped_at_the_clock_now() {
    let clock = Arc::new(FakeClock::at("2026-12-09T02:00:00Z".parse().unwrap()));
    let run_at = clock
        .now()
        .checked_sub(SignedDuration::from_hours(2))
        .unwrap();
    let hour_ago = clock
        .now()
        .checked_sub(SignedDuration::from_hours(1))
        .unwrap();
    let now = clock.now();

    // The handler gives up for good.
    let store = Arc::new(MemoryStore::new());
    store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            run_at,
            unique_key: None,
            max_attempts: 5,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(
        JobKind::tidy(),
        Arc::new(Scripted::failing(
            JobFailure::GiveUp("bad payload".to_string()),
            1,
        )),
    );
    assert!(worker.run_once().await.unwrap());
    let overview = store.overview(now, hour_ago, 5).await.unwrap();
    assert_eq!(
        overview.total(|c| c.failed),
        1,
        "the give-up is in the last hour"
    );
    assert_eq!(
        overview.failed[0].at, now,
        "the give-up is stamped at the clock's now, not the two-hour-old run_at"
    );

    // The retries are used up: attempt 1 of 1 fails with a retry time, which gives
    // the job up (attempts >= max_attempts).
    let store = Arc::new(MemoryStore::new());
    store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            run_at,
            unique_key: None,
            max_attempts: 1,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(
        JobKind::tidy(),
        Arc::new(Scripted::failing(
            JobFailure::Retry("model down".to_string()),
            1,
        )),
    );
    assert!(worker.run_once().await.unwrap());
    let overview = store.overview(now, hour_ago, 5).await.unwrap();
    assert_eq!(
        overview.total(|c| c.failed),
        1,
        "the exhausted retry is in the last hour"
    );
    assert_eq!(
        overview.failed[0].at, now,
        "the exhausted give-up is stamped at the clock's now, not the run_at"
    );
}

/// A handler slower than the timeout counts as a retry, not a give-up.
#[tokio::test]
async fn timeout_counts_as_retry() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Slow(AtomicUsize::new(0)));
    let mut worker =
        Worker::new(deps(store.clone(), clock.clone())).with_timeout(Duration::from_millis(50));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;

    assert!(worker.run_once().await.unwrap(), "the timed-out job ran");
    assert!(
        !worker.run_once().await.unwrap(),
        "not due until 30 s later"
    );

    clock.advance(SignedDuration::from_secs(31));
    assert!(worker.run_once().await.unwrap(), "came back as a retry");
    assert_eq!(handler.0.load(Ordering::SeqCst), 2);
}

/// A handler that always fails with `outcome` and records every `gave_up` call:
/// the attempt it saw and the error text. `delay` makes `run` sleep that long
/// first, for the timeout test.
struct GaveUpSpy {
    runs: AtomicUsize,
    outcome: JobFailure,
    delay: Duration,
    given_up: Mutex<Vec<(u32, String)>>,
}

impl GaveUpSpy {
    fn new(outcome: JobFailure) -> Self {
        Self {
            runs: AtomicUsize::new(0),
            outcome,
            delay: Duration::ZERO,
            given_up: Mutex::new(Vec::new()),
        }
    }
    /// Every `gave_up` call so far: the attempt it saw and the error.
    fn given_up(&self) -> Vec<(u32, String)> {
        self.given_up.lock().unwrap().clone()
    }
    /// How many runs.
    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl JobHandler for GaveUpSpy {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Err(self.outcome.clone())
    }
    async fn gave_up(&self, job: &Job, error: &str) {
        self.given_up
            .lock()
            .unwrap()
            .push((job.attempt, error.to_string()));
    }
}

/// A handler that retries and whose `gave_up` hangs: the lane must go on.
struct HangingGaveUp {
    runs: AtomicUsize,
}

#[async_trait]
impl JobHandler for HangingGaveUp {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Err(JobFailure::Retry("model down".to_string()))
    }
    async fn gave_up(&self, _job: &Job, _error: &str) {
        std::future::pending::<()>().await;
    }
}

/// The last retry — the attempt the store gives up on — calls the handler's
/// `gave_up` once, after the store's fail; an attempt below the maximum does
/// not call it.
#[tokio::test]
async fn the_last_retry_calls_gave_up_once() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(GaveUpSpy::new(JobFailure::Retry("model down".to_string())));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 2).await;

    assert!(worker.run_once().await.unwrap(), "the first attempt ran");
    assert!(
        handler.given_up().is_empty(),
        "an attempt below the maximum is not given up"
    );
    assert!(
        !worker.run_once().await.unwrap(),
        "not due until 30 s later"
    );

    clock.advance(SignedDuration::from_secs(31));
    assert!(worker.run_once().await.unwrap(), "the last attempt ran");
    let calls = handler.given_up();
    assert_eq!(
        calls.len(),
        1,
        "gave_up is called once, on the last attempt"
    );
    assert_eq!(calls[0].0, 2, "the call carries the job's last attempt");
    assert_eq!(calls[0].1, "model down");
}

/// A timeout on the last attempt is a retry the store gives up on: `gave_up`
/// is called with the timeout's own error.
#[tokio::test]
async fn a_timeout_on_the_last_attempt_calls_gave_up() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let mut spy = GaveUpSpy::new(JobFailure::Retry("never reached".to_string()));
    spy.delay = Duration::from_millis(300);
    let handler = Arc::new(spy);
    let mut worker =
        Worker::new(deps(store.clone(), clock.clone())).with_timeout(Duration::from_millis(50));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 1).await;

    assert!(worker.run_once().await.unwrap(), "the timed-out job ran");
    let calls = handler.given_up();
    assert_eq!(
        calls.len(),
        1,
        "the timeout on the last attempt is given up"
    );
    assert!(
        calls[0].1.contains("timed out"),
        "the error is the timeout's: {}",
        calls[0].1
    );
}

/// `GiveUp` is the handler's own decision: it has already acted, so the worker
/// never calls `gave_up` for it. The attempt is at the maximum (1 of 1), so a
/// wrong call in the give-up arm would be seen.
#[tokio::test]
async fn a_give_up_never_calls_gave_up() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(GaveUpSpy::new(JobFailure::GiveUp(
        "bad payload".to_string(),
    )));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 1).await;

    assert!(worker.run_once().await.unwrap());
    assert!(
        handler.given_up().is_empty(),
        "GiveUp is the handler's own decision, not the store's"
    );
}

/// `Wait` burns no attempt: even when the attempt count reaches the
/// maximum, the job is rescheduled and `gave_up` is never called.
#[tokio::test]
async fn a_wait_never_calls_gave_up() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let wait_at = clock
        .now()
        .checked_add(SignedDuration::from_hours(1))
        .unwrap();
    let handler = Arc::new(GaveUpSpy::new(JobFailure::Wait(wait_at)));
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 1).await;

    assert!(worker.run_once().await.unwrap());
    assert!(handler.given_up().is_empty(), "a wait is not a give-up");
    clock.advance(SignedDuration::from_hours(1));
    assert!(worker.run_once().await.unwrap(), "the job came back");
    assert_eq!(handler.runs(), 2, "the wait did not strand the job");
    assert!(
        handler.given_up().is_empty(),
        "a wait never gives up, on any attempt"
    );
}

/// A failed `store.fail` is the error `run_once` returns as today: the store did
/// not give the job up, so `gave_up` is not called.
#[tokio::test]
async fn a_failed_store_fail_does_not_call_gave_up() {
    let inner = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let store = Arc::new(HookedStore::new(inner.clone(), |name| {
        if name == "fail" {
            return Hook::Fail(StoreError::Backend("store down".into()));
        }
        Hook::Pass
    }));
    let handler = Arc::new(GaveUpSpy::new(JobFailure::Retry("model down".to_string())));
    let mut worker = Worker::new(Deps {
        store,
        files: Arc::new(common::EmptyFileStore),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(common::EmptyTranscriber),
        fetcher: Arc::new(common::EmptyPageFetcher),
        clock: clock.clone(),
        chat: Arc::new(common::fakes::RefusingChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    });
    worker.register(JobKind::tidy(), handler.clone());
    inner
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            run_at: clock.now(),
            unique_key: None,
            max_attempts: 1,
        })
        .await
        .unwrap();

    let result = worker.run_once().await;
    assert!(result.is_err(), "the failed store.fail is the error");
    assert!(
        handler.given_up().is_empty(),
        "the store did not give the job up, so the handler is not told"
    );
}

/// A `gave_up` that hangs forever is stopped by the worker's timeout: the lane
/// goes on and the next job runs. The outer 5 s timeout around each `run_once`
/// makes a missing worker timeout fail the test instead of blocking it.
#[tokio::test]
async fn a_hung_gave_up_does_not_block_the_lane() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(HangingGaveUp {
        runs: AtomicUsize::new(0),
    });
    let mut worker =
        Worker::new(deps(store.clone(), clock.clone())).with_timeout(Duration::from_millis(50));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 1).await;

    let first = tokio::time::timeout(Duration::from_secs(5), worker.run_once())
        .await
        .expect("the worker's timeout stops the hung give-up; the lane goes on");
    assert!(first.unwrap(), "the first job ran");
    enqueue_tidy(&store, &clock, 1).await;
    let second = tokio::time::timeout(Duration::from_secs(5), worker.run_once())
        .await
        .expect("the next job runs");
    assert!(second.unwrap(), "the next job ran");
    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        2,
        "both jobs ran: the hung give-up did not block the lane"
    );
}

/// Jobs of unregistered kinds are left alone.
#[tokio::test]
async fn unregistered_kinds_are_left_alone() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::process_capture(), Arc::new(Scripted::ok()));
    enqueue_tidy(&store, &clock, 3).await;

    assert!(!worker.run_once().await.unwrap(), "tidy is not registered");
    // The job is still queued: registering tidy now runs it.
    worker.register(JobKind::tidy(), Arc::new(Scripted::ok()));
    assert!(worker.run_once().await.unwrap());
}

/// A handler that counts its runs and signals `notify`, then succeeds.
struct Notifying {
    notify: Arc<Notify>,
    runs: AtomicUsize,
}

#[async_trait]
impl JobHandler for Notifying {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_one();
        Ok(())
    }
}

/// A store wrapper whose `claim` fails on its first call, then delegates to the inner store:
/// proves a transient store outage does not stop the worker: a store
/// error in `claim` is logged and the loop goes on, so the job still runs and completes.
/// Paused time keeps the 2 s idle sleeps from slowing the test.
#[tokio::test(start_paused = true)]
async fn run_keeps_going_after_a_store_error() {
    let inner = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let notify = Arc::new(Notify::new());
    let handler = Arc::new(Notifying {
        notify: notify.clone(),
        runs: AtomicUsize::new(0),
    });

    // The worker's store: `claim` fails once, then delegates to `inner`.
    let claims = Arc::new(AtomicUsize::new(0));
    let deps = Deps {
        store: Arc::new(HookedStore::new(inner.clone(), move |name| {
            if name == "claim" && claims.fetch_add(1, Ordering::SeqCst) == 0 {
                return Hook::Fail(StoreError::Backend("simulated store outage".into()));
            }
            Hook::Pass
        })),
        files: Arc::new(common::EmptyFileStore),
        models: Arc::new(ScriptedModels::new()),
        transcriber: Arc::new(common::EmptyTranscriber),
        fetcher: Arc::new(common::EmptyPageFetcher),
        clock: clock.clone(),
        chat: Arc::new(common::fakes::RefusingChat),
        embedder: None,
        notifier: None,
        home: Vec::new(),
        morning_on_first_message: false,
        morning_at: None,
        quiet_hours: None,
        attention: Default::default(),
    };
    let mut worker = Worker::new(deps);
    worker.register(JobKind::tidy(), handler.clone());

    inner
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: serde_json::json!({}),
            run_at: clock.now(),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap();

    // Shutdown fires once the handler has run.
    let shutdown = async move {
        notify.notified().await;
    };
    worker.run(shutdown).await.unwrap();

    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        1,
        "the handler ran once"
    );
    assert!(
        inner
            .claim(
                &[JobKind::tidy()],
                clock.now(),
                SignedDuration::from_mins(10)
            )
            .await
            .unwrap()
            .is_none(),
        "the job completed"
    );
}

/// The builder keeps the lease above the handler timeout. A lease
/// at or below the timeout would let a second hub claim a job whose handler may still
/// be running, so an unsafe lease is raised above the timeout; a safe one is kept.
#[test]
fn the_builder_keeps_the_lease_above_the_timeout() {
    let deps = deps(Arc::new(MemoryStore::new()), Arc::new(FakeClock::new()));
    // The dream lane's shape: a 75-minute timeout with a 10-minute
    // lease is unsafe — the lease is raised above the timeout.
    let worker = Worker::new(deps.clone())
        .with_timeout(Duration::from_mins(75))
        .with_lease(SignedDuration::from_mins(10));
    let lease_secs = worker.lease().as_secs();
    let timeout_secs = i64::try_from(worker.timeout().as_secs()).unwrap_or(i64::MAX);
    assert!(
        lease_secs > timeout_secs,
        "the lease ({lease_secs}s) must outlast the timeout ({timeout_secs}s)"
    );
    // A lease safely above the timeout is kept as it is.
    let worker = Worker::new(deps)
        .with_timeout(Duration::from_mins(75))
        .with_lease(SignedDuration::from_mins(80));
    assert_eq!(worker.lease().as_secs(), 80 * 60);
    assert_eq!(worker.timeout(), Duration::from_mins(75));
}

/// A handler that signals `started` when it begins, then waits for `finish` before
/// returning `Ok`: the drain tests gate the handler with a `Notify` and let it finish
/// on a word, so the handler is provably still running when the flag is set.
struct Gated {
    started: Arc<Notify>,
    finish: Arc<Notify>,
    runs: AtomicUsize,
}

#[async_trait]
impl JobHandler for Gated {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.started.notify_waiters();
        self.finish.notified().await;
        Ok(())
    }
}

/// A handler whose `run` returns `Retry` and whose `gave_up` is gated: it signals
/// `started`, waits for `finish`, then sets `done`. The drain must wait for `gave_up`
/// too — it runs inside `run_once`, after the store's fail.
struct GaveUpGated {
    started: Arc<Notify>,
    finish: Arc<Notify>,
    done: AtomicBool,
}

#[async_trait]
impl JobHandler for GaveUpGated {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        Err(JobFailure::Retry("model down".to_string()))
    }
    async fn gave_up(&self, _job: &Job, _error: &str) {
        self.started.notify_waiters();
        self.finish.notified().await;
        self.done.store(true, Ordering::SeqCst);
    }
}

/// The drain waits for `gave_up` too: a handler whose `run` returns `Retry` and whose
/// `gave_up` is gated — after the flag the worker is still inside the run (200 ms), and
/// the flag is set only after `gave_up` finishes. `max_attempts` 1, so the first run is
/// the last and `gave_up` runs.
#[tokio::test]
async fn draining_waits_for_gave_up() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let handler = Arc::new(GaveUpGated {
        started: started.clone(),
        finish: finish.clone(),
        done: AtomicBool::new(false),
    });
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 1).await;

    let (drain_tx, drain_rx) = watch::channel(false);
    let mut running = tokio::spawn(async move {
        worker
            .run_draining(std::future::pending::<()>(), drain_rx)
            .await
    });
    started.notified().await;
    drain_tx.send(true).unwrap();
    // The flag does not stop the running gave_up: 200 ms later the worker is still
    // inside the run.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut running)
            .await
            .is_err(),
        "the drain flag does not interrupt the running gave_up"
    );
    finish.notify_waiters();
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("run_draining returns once the running gave_up is done");
    assert!(
        result.unwrap().is_ok(),
        "run_draining returns Ok once the run is done"
    );
    assert!(
        handler.done.load(Ordering::SeqCst),
        "the flag is set only after gave_up finished"
    );
}

/// Draining finishes the running job and claims nothing new: drain while the first of
/// two queued jobs runs — the handler is not interrupted (200 ms after the flag the
/// worker is still inside the run), the job completes, `run_draining` returns, and past
/// the lease only the second job is claimable, then nothing. A drain that raced
/// `run_once` against the flag would drop the handler mid-run: the job would stay
/// claimed and unfinished, and past its lease the first job would be claimable again —
/// the third claim below would be `Some`, not `None`.
#[tokio::test]
async fn draining_finishes_the_running_job_and_claims_no_other() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let handler = Arc::new(Gated {
        started: started.clone(),
        finish: finish.clone(),
        runs: AtomicUsize::new(0),
    });
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;
    enqueue_tidy(&store, &clock, 3).await;

    let (drain_tx, drain_rx) = watch::channel(false);
    let mut running = tokio::spawn(async move {
        worker
            .run_draining(std::future::pending::<()>(), drain_rx)
            .await
    });
    started.notified().await;
    drain_tx.send(true).unwrap();
    // The flag does not stop the running handler: 200 ms later the worker is still
    // inside the run.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut running)
            .await
            .is_err(),
        "the drain flag does not interrupt the running handler"
    );
    finish.notify_waiters();
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("run_draining returns once the running job is done");
    assert!(
        result.unwrap().is_ok(),
        "run_draining returns Ok once no handler is running"
    );
    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        1,
        "the running job ran once, not cancelled"
    );
    // The first job completed: past the lease, only the second job is claimable.
    clock.advance(SignedDuration::from_mins(11));
    let second = store
        .claim(
            &[JobKind::tidy()],
            clock.now(),
            SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(second.is_some(), "the second job is still queued");
    let third = store
        .claim(
            &[JobKind::tidy()],
            clock.now(),
            SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(third.is_none(), "and nothing after it");
}

/// An idle worker returns at once when the flag is already true: the loop checks the
/// flag before any claim, so a job queued before the start never runs.
#[tokio::test(start_paused = true)]
async fn draining_an_idle_worker_returns_at_once() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Scripted::ok());
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;
    // The sender is dropped right away; the value is already true, so the loop-top
    // check ends the worker before any wait.
    let (drain_tx, drain_rx) = watch::channel(true);
    drop(drain_tx);
    worker
        .run_draining(std::future::pending::<()>(), drain_rx)
        .await
        .unwrap();
    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        0,
        "the queued job never ran"
    );
    let job = store
        .claim(
            &[JobKind::tidy()],
            clock.now(),
            SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(job.is_some(), "the job is still queued");
}

/// The idle sleep wakes on the flag's change: a worker with no job due sleeps in its
/// 2 s pause; the flag set during it ends the worker at once, without the clock moving
/// past the pause. A worker that only checked after the pause would still be sleeping
/// here.
#[tokio::test(start_paused = true)]
async fn draining_wakes_the_idle_sleep() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let mut worker = Worker::new(deps(store, clock));
    worker.register(JobKind::tidy(), Arc::new(Scripted::ok()));
    let (drain_tx, drain_rx) = watch::channel(false);
    let mut running = tokio::spawn(async move {
        worker
            .run_draining(std::future::pending::<()>(), drain_rx)
            .await
    });
    // Let the worker reach the idle pause (a paused 1 ms step advances the clock).
    tokio::time::sleep(Duration::from_millis(1)).await;
    drain_tx.send(true).unwrap();
    // The wake happens without the clock moving past the 2 s pause: the handle is
    // ready as soon as the flag is set.
    let result = tokio::time::timeout(Duration::from_millis(1), &mut running).await;
    assert!(result.is_ok(), "the flag woke the idle pause");
    assert!(result.unwrap().is_ok(), "the worker returns Ok on the wake");
}

/// Shutdown during a running handler returns and drops it: the handler never finishes
/// (its gate stays closed), the job stays claimed, and `run_draining` returns Ok on the
/// shutdown.
#[tokio::test]
async fn shutdown_during_a_running_handler_returns_and_drops_it() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let handler = Arc::new(Gated {
        started: started.clone(),
        finish: finish.clone(),
        runs: AtomicUsize::new(0),
    });
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;

    // The shutdown resolves on a word the test sends once the handler is running.
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown = async move {
        let _ = shutdown_rx.await;
    };
    let (drain_tx, drain_rx) = watch::channel(false);
    drop(drain_tx); // never drain
    let running = tokio::spawn(async move { worker.run_draining(shutdown, drain_rx).await });
    started.notified().await;
    shutdown_tx.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("the shutdown ends the worker");
    assert!(
        result.unwrap().is_ok(),
        "run_draining returns Ok on shutdown"
    );
    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        1,
        "the handler started once"
    );
    // The dropped run left the job claimed, not completed: it is still locked.
    let job = store
        .claim(
            &[JobKind::tidy()],
            clock.now(),
            SignedDuration::from_mins(10),
        )
        .await
        .unwrap();
    assert!(
        job.is_none(),
        "the dropped run left the job claimed, not completed"
    );
}

/// Shutdown wakes the idle sleep: a worker with no job due sleeps in its 2 s pause;
/// the shutdown ends it at once, without the clock moving past the pause. A worker
/// that did not race the shutdown in the pause would still be sleeping here.
#[tokio::test(start_paused = true)]
async fn shutdown_wakes_the_idle_sleep() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let mut worker = Worker::new(deps(store, clock));
    worker.register(JobKind::tidy(), Arc::new(Scripted::ok()));
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown = async move {
        let _ = shutdown_rx.await;
    };
    let (drain_tx, drain_rx) = watch::channel(false);
    drop(drain_tx); // never drain
    let mut running = tokio::spawn(async move { worker.run_draining(shutdown, drain_rx).await });
    // Let the worker reach the idle pause (a paused 1 ms step advances the clock).
    tokio::time::sleep(Duration::from_millis(1)).await;
    shutdown_tx.send(()).unwrap();
    // The wake happens without the clock moving past the 2 s pause: the handle is
    // ready as soon as the shutdown is sent.
    let result = tokio::time::timeout(Duration::from_millis(1), &mut running).await;
    assert!(result.is_ok(), "the shutdown woke the idle pause");
    assert!(result.unwrap().is_ok(), "the worker returns Ok on the wake");
}

/// A dropped sender with the value false neither ends the worker nor stops it from
/// running a job queued later: the wake arm disables itself — only `Ok(_) =` does that;
/// `_ =` would fire on the closed channel and end the worker at once, before the job
/// is queued. With paused time, the job runs when the clock moves past the pause.
#[tokio::test(start_paused = true)]
async fn a_dropped_sender_neither_ends_the_worker_nor_stops_it() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let handler = Arc::new(Scripted::ok());
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    let (drain_tx, drain_rx) = watch::channel(false);
    drop(drain_tx); // never drain
    let mut running = tokio::spawn(async move {
        worker
            .run_draining(std::future::pending::<()>(), drain_rx)
            .await
    });
    // Let the worker reach its idle pause (a paused 1 ms step advances the clock).
    tokio::time::sleep(Duration::from_millis(1)).await;
    // A job queued later still runs.
    enqueue_tidy(&store, &clock, 3).await;
    // Move the clock past the idle pause and let the woken worker run the job.
    tokio::time::advance(Duration::from_secs(3)).await;
    for _ in 0..8 {
        if handler.runs.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        handler.runs.load(Ordering::SeqCst),
        1,
        "the job queued later ran"
    );
    // The worker did not end: it is in its next idle pause.
    assert!(
        tokio::time::timeout(Duration::from_millis(1), &mut running)
            .await
            .is_err(),
        "the worker did not end on the dropped sender"
    );
}

/// The worker knows the kind it is running: during a run the kind is listed, after the
/// run it is gone, and after a run dropped mid-handler it is gone too (the guard clears
/// on the drop), so the restart's log line never names a stale kind.
#[tokio::test]
async fn running_kinds_lists_the_running_kind_and_clears_it() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let handler = Arc::new(Gated {
        started: started.clone(),
        finish: finish.clone(),
        runs: AtomicUsize::new(0),
    });
    let mut worker = Worker::new(deps(store.clone(), clock.clone()));
    worker.register(JobKind::tidy(), handler.clone());
    enqueue_tidy(&store, &clock, 3).await;

    let worker = Arc::new(worker);
    let running = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    started.notified().await;
    assert_eq!(
        worker.running_kinds(),
        vec![JobKind::tidy()],
        "during the run the kind is listed"
    );
    finish.notify_waiters();
    running.await.unwrap().unwrap();
    assert!(
        worker.running_kinds().is_empty(),
        "after the run the kind is gone"
    );

    // A run dropped mid-handler clears the kind too: the timeout cancels the future
    // while the handler is gated, and the guard clears on the drop.
    enqueue_tidy(&store, &clock, 3).await;
    let dropped = tokio::time::timeout(Duration::from_millis(50), worker.run_once()).await;
    assert!(dropped.is_err(), "the run was dropped mid-handler");
    assert!(
        worker.running_kinds().is_empty(),
        "after a dropped run the kind is gone"
    );
    assert_eq!(handler.runs.load(Ordering::SeqCst), 2, "both runs started");
}
