//! The job queue port: enqueue, claim, complete, fail with backoff, schedule
//! recurring. Implemented by `letopis-store` and by the testkit. Moved out of
//! [`super::store`] so the persistence ports stay under the size limit; the
//! path [`crate::ports::JobQueue`] is unchanged.

use crate::error::StoreError;
use crate::ids::JobId;
use crate::job::{Job, JobKind, JobsOverview, NewJob};
use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};

/// The job queue.
#[async_trait]
pub trait JobQueue: Send + Sync {
    /// Enqueues a job. Returns `None` when a job with the same `unique_key` already exists and
    /// is not finished.
    async fn enqueue(&self, job: NewJob) -> Result<Option<JobId>, StoreError>;
    /// Claims the next due job of one of `kinds` for `lease`; another worker can claim it again
    /// after the lease ends. Increments its attempt count.
    async fn claim(
        &self,
        kinds: &[JobKind],
        now: Timestamp,
        lease: SignedDuration,
    ) -> Result<Option<Job>, StoreError>;
    /// Marks a job finished.
    async fn complete(&self, id: JobId, at: Timestamp) -> Result<(), StoreError>;
    /// Records a failure at `at` — the instant the caller observed it, from its clock
    /// (R14). With `retry_at`, the job runs again then (unless it has used all its
    /// attempts) and its `finished_at` is unchanged; a given-up job (no retry, or
    /// attempts used up) finishes at `at`, so a late failure still lands in the last
    /// 24 hours' failures.
    async fn fail(
        &self,
        id: JobId,
        error: &str,
        at: Timestamp,
        retry_at: Option<Timestamp>,
    ) -> Result<(), StoreError>;
    /// Puts a claimed job back into the queue at `run_at` **without** burning an
    /// attempt: `claim` incremented the attempt
    /// count, so this undoes that increment — a job waiting on the monthly budget
    /// comes back with the attempt count it had before the claim, so it is never
    /// given up for the budget and never stranded (the claim only takes jobs with
    /// `attempts < max_attempts`). The lock is released. A job that does not exist
    /// or is already finished is a [`StoreError::NotFound`].
    async fn reschedule(&self, id: JobId, run_at: Timestamp) -> Result<(), StoreError>;
    /// Whether any job — in any state, queued, done or given up — has this unique key.
    /// The scheduler uses it to know a recurring job has already run or is running;
    /// `enqueue`'s own key check only covers jobs that are not finished.
    async fn seen(&self, unique_key: &str) -> Result<bool, StoreError>;
    /// How many jobs of these kinds are due (`run_at <= now`) and not finished:
    /// queued or locked, a given-up job does not count. A retry backing off into the
    /// future does not count — it must not hold up the dreaming run.
    /// The dreaming run waits for the interactive kinds to drain before starting a
    /// module.
    async fn queued(&self, kinds: &[JobKind], now: Timestamp) -> Result<u32, StoreError>;
    /// How many jobs of these kinds are **unfinished** — queued, running or
    /// retrying — and were created at or after `since`. A job's `created_at` is the
    /// run time it carried when it was queued, so a card queued yesterday does not
    /// count on a later day. The attention budget reads it: the ask lands
    /// on the ledger when the card sends, so the queue holds the day's room until
    /// then. A done or given-up job never counts.
    async fn queued_since(&self, kinds: &[JobKind], since: Timestamp) -> Result<u32, StoreError>;
    /// How many jobs of these kinds are **unfinished** — queued (due or backing
    /// off into the future) or running (claimed): the one-at-a-time guard of
    /// `/eval`. A done or given-up job never counts. Unlike
    /// [`queued`](Self::queued), a job whose run time is in the future counts —
    /// it will run again, so a second run must not start beside it.
    async fn active(&self, kinds: &[JobKind]) -> Result<u32, StoreError>;
    /// The earliest `run_at` **strictly after** `now` among the unfinished jobs —
    /// queued, locked or backing off (a retry); a done or given-up job never
    /// counts, and `None` comes back when nothing unfinished lies ahead. The
    /// simulation's `until` step reads it to know the next time a queued job will
    /// run, so the clock can jump straight there: a job with a past `run_at` (one
    /// no lane handles, say) must not hide the retries behind it.
    async fn earliest_run_at_after(&self, now: Timestamp) -> Result<Option<Timestamp>, StoreError>;
    /// The unfinished jobs due at `now` (`run_at <= now`), counted per kind: a due
    /// job the queue still holds is one no worker claimed — a kind no lane handles,
    /// which the sim's summary lists as unhandled. A done or given-up job never
    /// counts.
    async fn due_counts(&self, now: Timestamp) -> Result<Vec<(JobKind, u32)>, StoreError>;
    /// What is queued, running and failing as of `now`: one count row per kind with
    /// anything to say (done and failed counted from `since` on), and the newest
    /// `failed_limit` failed jobs finished at or after `since`, newest first.
    async fn overview(
        &self,
        now: Timestamp,
        since: Timestamp,
        failed_limit: u32,
    ) -> Result<JobsOverview, StoreError>;
}
