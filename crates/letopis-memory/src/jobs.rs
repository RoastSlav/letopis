//! The job queue.

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::error::StoreError;
use letopis_core::ids::JobId;
use letopis_core::job::{
    FailedJob, Job, JobCount, JobKind, JobsOverview, LAST_ATTEMPT_DIED, NewJob,
};
use letopis_core::ports::JobQueue;

use super::{JobRow, MemoryStore};

#[async_trait]
impl JobQueue for MemoryStore {
    async fn enqueue(&self, job: NewJob) -> Result<Option<JobId>, StoreError> {
        let mut state = self.lock();
        if let Some(key) = &job.unique_key {
            let taken = state
                .jobs
                .iter()
                .any(|j| j.unique_key.as_deref() == Some(key) && !j.finished);
            if taken {
                return Ok(None);
            }
        }
        let row = JobRow {
            id: JobId::new(),
            kind: job.kind,
            payload: job.payload,
            run_at: job.run_at,
            created_at: job.run_at,
            unique_key: job.unique_key,
            max_attempts: job.max_attempts,
            attempt: 0,
            locked_until: None,
            finished: false,
            last_error: None,
            failed: false,
            finished_at: None,
        };
        let id = row.id;
        state.jobs.push(row);
        Ok(Some(id))
    }

    /// Claims the next due job of one of `kinds` for `lease`. First it gives up the
    /// jobs whose last attempt died: a crash mid-run leaves them locked with
    /// `attempt = max_attempts`, a claim never takes them again and nothing reports
    /// them — once their lease has ended they are marked given up, the state and
    /// columns a normal give-up uses ([`fail`](JobQueue::fail)), except
    /// `finished_at`, which is the time `claim` runs at: `/status` counts only the
    /// last 24 hours, and a job that died before a long downtime must still show
    /// up. A job whose lease still runs is not touched.
    async fn claim(
        &self,
        kinds: &[JobKind],
        now: Timestamp,
        lease: SignedDuration,
    ) -> Result<Option<Job>, StoreError> {
        let mut state = self.lock();
        for job in state
            .jobs
            .iter_mut()
            .filter(|j| !j.finished && j.attempt >= j.max_attempts)
            .filter(|j| j.locked_until.is_some_and(|until| until <= now))
        {
            job.finished = true;
            job.failed = true;
            job.last_error = Some(LAST_ATTEMPT_DIED.to_string());
            // The give-up is stamped at the time `claim` runs at, not at the dead
            // run's `run_at`: `/status` counts only the last 24 hours, and a job
            // that died before a long downtime must still show up.
            job.finished_at = Some(now);
            job.locked_until = None;
        }
        let candidate = state
            .jobs
            .iter_mut()
            .filter(|j| !j.finished)
            .filter(|j| j.run_at <= now)
            .filter(|j| kinds.contains(&j.kind))
            .filter(|j| j.locked_until.is_none_or(|until| until <= now))
            .filter(|j| j.attempt < j.max_attempts)
            .min_by_key(|j| j.run_at);
        let Some(job) = candidate else {
            return Ok(None);
        };
        job.attempt += 1;
        job.locked_until = Some(
            now.checked_add(lease)
                .map_err(|e| StoreError::Backend(format!("lease overflow: {e}")))?,
        );
        Ok(Some(Job {
            id: job.id,
            kind: job.kind.clone(),
            payload: job.payload.clone(),
            attempt: job.attempt,
            max_attempts: job.max_attempts,
            unique_key: job.unique_key.clone(),
        }))
    }

    /// Marks a job finished: `finished` and the finish time, the lock released.
    async fn complete(&self, id: JobId, at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        let job = state
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("job {id}")))?;
        job.finished = true;
        job.finished_at = Some(at);
        job.locked_until = None;
        Ok(())
    }

    /// Records a failure at `at`, the instant the caller observed it: the error is
    /// kept, and when the job is given up (no retry time, or the attempts used up —
    /// the rule Postgres applies) it becomes `failed` with `finished_at` the given
    /// `at`, before `run_at` moves to the retry time.
    async fn fail(
        &self,
        id: JobId,
        error: &str,
        at: Timestamp,
        retry_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let job = state
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("job {id}")))?;
        job.locked_until = None;
        job.last_error = Some(error.to_string());
        if retry_at.is_none() || job.attempt >= job.max_attempts {
            job.finished = true;
            job.failed = true;
            job.finished_at = Some(at);
        }
        if let Some(at) = retry_at {
            job.run_at = at;
        }
        Ok(())
    }

    /// Puts a claimed job back into the queue at `run_at` **without** burning an
    /// attempt: `claim` incremented `attempt`, so
    /// this undoes that increment — a job waiting on the monthly budget comes back
    /// with the same attempt count it had before the claim, so it is never given up
    /// for the budget and never stranded (the claim filter `attempt < max_attempts`
    /// would otherwise drop it once the waits reached the limit). The lock is
    /// released; a finished job is not resurrected.
    async fn reschedule(&self, id: JobId, run_at: Timestamp) -> Result<(), StoreError> {
        let mut state = self.lock();
        let job = state
            .jobs
            .iter_mut()
            .find(|j| j.id == id && !j.finished)
            .ok_or_else(|| StoreError::NotFound(format!("job {id}")))?;
        job.run_at = run_at;
        job.locked_until = None;
        job.attempt = job.attempt.saturating_sub(1);
        Ok(())
    }

    /// Whether any job — in any state — has this unique key.
    async fn seen(&self, unique_key: &str) -> Result<bool, StoreError> {
        let state = self.lock();
        Ok(state
            .jobs
            .iter()
            .any(|j| j.unique_key.as_deref() == Some(unique_key)))
    }

    /// How many jobs of these kinds are due (`run_at <= now`) and not finished:
    /// a retry backing off into the future is not due yet.
    async fn queued(&self, kinds: &[JobKind], now: Timestamp) -> Result<u32, StoreError> {
        let state = self.lock();
        Ok(state
            .jobs
            .iter()
            .filter(|j| !j.finished && j.run_at <= now && kinds.contains(&j.kind))
            .count() as u32)
    }

    /// How many jobs of these kinds are unfinished — queued, running or retrying —
    /// and were created at or after `since`: `created_at` is the run time the job
    /// carried when it was queued, so a job queued before `since` does not count
    /// whatever its retry time is. Done and given-up jobs never count.
    async fn queued_since(&self, kinds: &[JobKind], since: Timestamp) -> Result<u32, StoreError> {
        let state = self.lock();
        Ok(state
            .jobs
            .iter()
            .filter(|j| !j.finished && j.created_at >= since && kinds.contains(&j.kind))
            .count() as u32)
    }

    /// How many jobs of these kinds are unfinished: queued —
    /// due or backing off into the future — or running (claimed). A finished
    /// (done or given-up) job never counts.
    async fn active(&self, kinds: &[JobKind]) -> Result<u32, StoreError> {
        let state = self.lock();
        Ok(state
            .jobs
            .iter()
            .filter(|j| !j.finished && kinds.contains(&j.kind))
            .count() as u32)
    }

    /// The earliest `run_at` strictly after `now` among the unfinished jobs; `None`
    /// when nothing unfinished lies ahead.
    async fn earliest_run_at_after(&self, now: Timestamp) -> Result<Option<Timestamp>, StoreError> {
        let state = self.lock();
        Ok(state
            .jobs
            .iter()
            .filter(|j| !j.finished && j.run_at > now)
            .map(|j| j.run_at)
            .min())
    }

    /// The unfinished jobs due at `now`, counted per kind.
    async fn due_counts(&self, now: Timestamp) -> Result<Vec<(JobKind, u32)>, StoreError> {
        let state = self.lock();
        let mut counts: Vec<(JobKind, u32)> = Vec::new();
        for job in state.jobs.iter().filter(|j| !j.finished && j.run_at <= now) {
            match counts.iter_mut().find(|(kind, _)| *kind == job.kind) {
                Some((_, count)) => *count += 1,
                None => counts.push((job.kind.clone(), 1)),
            }
        }
        counts.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        Ok(counts)
    }

    /// The queue overview: running is a claimed job (`locked_until > now`), queued
    /// the rest of the unfinished; done and failed count from `since` on. The
    /// failed list is newest first (ties by id), errors cut to 500 characters.
    async fn overview(
        &self,
        now: Timestamp,
        since: Timestamp,
        failed_limit: u32,
    ) -> Result<JobsOverview, StoreError> {
        let state = self.lock();
        let mut counts: Vec<JobCount> = Vec::new();
        let mut failed: Vec<FailedJob> = Vec::new();
        for job in &state.jobs {
            let running = !job.finished && job.locked_until.is_some_and(|until| until > now);
            let queued = !job.finished && !running;
            let recent = job.finished_at.is_some_and(|at| at >= since);
            let done = job.finished && !job.failed && recent;
            let failed_here = job.finished && job.failed && recent;
            match counts.iter_mut().find(|c| c.kind == job.kind) {
                Some(row) => {
                    row.queued += u32::from(queued);
                    row.running += u32::from(running);
                    row.done += u32::from(done);
                    row.failed += u32::from(failed_here);
                }
                None => counts.push(JobCount {
                    kind: job.kind.clone(),
                    queued: u32::from(queued),
                    running: u32::from(running),
                    done: u32::from(done),
                    failed: u32::from(failed_here),
                }),
            }
            if let (true, Some(at)) = (failed_here, job.finished_at) {
                failed.push(FailedJob {
                    id: job.id,
                    kind: job.kind.clone(),
                    error: cut_error(job.last_error.as_deref().unwrap_or("")),
                    attempts: job.attempt,
                    max_attempts: job.max_attempts,
                    at,
                });
            }
        }
        counts.retain(|c| c.queued > 0 || c.running > 0 || c.done > 0 || c.failed > 0);
        counts.sort_by(|a, b| a.kind.as_str().cmp(b.kind.as_str()));
        failed.sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
        failed.truncate(failed_limit as usize);
        Ok(JobsOverview { counts, failed })
    }
}

/// The error text cut to 500 characters, as the overview shows it.
fn cut_error(error: &str) -> String {
    error.chars().take(500).collect()
}
