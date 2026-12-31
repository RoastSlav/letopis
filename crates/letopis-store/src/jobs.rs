//! The job queue: enqueue, claim with a lease, complete and fail.

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::{
    error::StoreError,
    ids::JobId,
    job::{FailedJob, Job, JobCount, JobKind, JobsOverview, LAST_ATTEMPT_DIED, NewJob},
    ports::JobQueue,
};

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A claimed job row as sqlx reads it: id, kind, payload, unique key and the attempt counts.
type ClaimRow = (
    uuid::Uuid,
    String,
    serde_json::Value,
    Option<String>,
    i32,
    i32,
);

/// Turns a claimed row into [`Job`]; the counts are non-negative by the queue's rules.
fn into_job(row: ClaimRow) -> Result<Job, StoreError> {
    let (id, kind, payload, unique_key, attempts, max_attempts) = row;
    Ok(Job {
        id: JobId(id),
        kind: JobKind(kind),
        payload,
        attempt: u32::try_from(attempts).map_err(|_| backend(format!("attempts {attempts}")))?,
        max_attempts: u32::try_from(max_attempts)
            .map_err(|_| backend(format!("max_attempts {max_attempts}")))?,
        unique_key,
    })
}

/// A job whose id does not exist.
fn not_found(id: JobId) -> StoreError {
    StoreError::NotFound(format!("job {id}"))
}

/// A database count as `u32`; one that does not fit is a backend error.
fn count_u32(count: i64) -> Result<u32, StoreError> {
    u32::try_from(count).map_err(|_| backend(format!("job count {count} does not fit")))
}

/// The error text cut to 500 characters, as the overview shows it.
fn cut_error(error: &str) -> String {
    error.chars().take(500).collect()
}

#[async_trait]
impl JobQueue for PgStore {
    /// Enqueues a job. A `unique_key` still queued makes the insert a no-op, so `None` comes
    /// back; the partial unique index `jobs_unique_live` decides.
    async fn enqueue(&self, job: NewJob) -> Result<Option<JobId>, StoreError> {
        let id = JobId::new();
        // `created_at` is the time the job is due to run: `NewJob` carries no other clock.
        let inserted = sqlx::query_scalar::<_, uuid::Uuid>(
            "INSERT INTO jobs (id, kind, payload, run_at, unique_key, max_attempts, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $4)
             ON CONFLICT DO NOTHING
             RETURNING id",
        )
        .bind(id.0)
        .bind(job.kind.as_str())
        .bind(&job.payload)
        .bind(to_db(job.run_at))
        .bind(job.unique_key.as_deref())
        .bind(
            i32::try_from(job.max_attempts)
                .map_err(|_| backend("max_attempts does not fit the database"))?,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        Ok(inserted.map(JobId))
    }

    /// Claims the next due job of one of `kinds` for `lease`, in two statements: the
    /// given-up marking below, then the claim itself — its row lock and
    /// `SKIP LOCKED` keep two workers from taking the same job. Attempts go up by one.
    ///
    /// First it gives up the jobs whose last attempt died: a crash mid-run leaves them
    /// queued or locked with `attempts = max_attempts`, a claim never takes them again and
    /// nothing reports them — once their lease has ended they are marked given up, the state
    /// and columns a normal give-up uses ([`fail`](Self::fail)), except `finished_at`, which
    /// is the time `claim` runs at: `/status` counts only the last 24 hours, and a job that
    /// died before a long downtime must still show up. A job whose lease still runs is not
    /// touched.
    async fn claim(
        &self,
        kinds: &[JobKind],
        now: Timestamp,
        lease: SignedDuration,
    ) -> Result<Option<Job>, StoreError> {
        let until = to_db(
            now.checked_add(lease)
                .map_err(|e| backend(format!("lease overflow: {e}")))?,
        );
        sqlx::query(
            "UPDATE jobs SET
                 state = 'failed',
                 last_error = $1,
                 finished_at = $2,
                 locked_until = NULL
              WHERE state = 'queued'
                AND attempts >= max_attempts
                AND locked_until IS NOT NULL
                AND locked_until <= $2",
        )
        .bind(LAST_ATTEMPT_DIED)
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        let row = sqlx::query_as::<_, ClaimRow>(
            "UPDATE jobs SET locked_until = $2, attempts = attempts + 1
             WHERE id = (
                 SELECT id FROM jobs
                 WHERE state = 'queued' AND run_at <= $1 AND kind = ANY($3)
                   AND attempts < max_attempts
                   AND (locked_until IS NULL OR locked_until <= $1)
                 ORDER BY run_at, id
                 FOR UPDATE SKIP LOCKED LIMIT 1)
             RETURNING id, kind, payload, unique_key, attempts, max_attempts",
        )
        .bind(to_db(now))
        .bind(until)
        .bind(kinds.iter().map(JobKind::as_str).collect::<Vec<_>>())
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.map(into_job).transpose()
    }

    /// Marks a job finished: state `done`, `finished_at`, and the lock released.
    async fn complete(&self, id: JobId, at: Timestamp) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE jobs SET state = 'done', finished_at = $2, locked_until = NULL
             WHERE id = $1",
        )
        .bind(id.0)
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(not_found(id));
        }
        Ok(())
    }

    /// Records a failure at `at`, the instant the caller observed it. With `retry_at`
    /// the job runs again then, unless it has used all its attempts; without, it is
    /// given up. Either way the lock is released and the error kept. A given-up job's
    /// `finished_at` is `at`: a job that failed late still lands in the last 24 hours'
    /// failures, not at its scheduled time.
    async fn fail(
        &self,
        id: JobId,
        error: &str,
        at: Timestamp,
        retry_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE jobs SET
                 last_error = $2,
                 run_at = COALESCE($3, run_at),
                 locked_until = NULL,
                 state = CASE WHEN $3 IS NULL OR attempts >= max_attempts
                              THEN 'failed' ELSE 'queued' END,
                 finished_at = CASE WHEN $3 IS NULL OR attempts >= max_attempts
                                    THEN $4 ELSE finished_at END
             WHERE id = $1",
        )
        .bind(id.0)
        .bind(error)
        .bind(retry_at.map(to_db))
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(not_found(id));
        }
        Ok(())
    }

    /// Puts a claimed job back into the queue at `run_at` **without** burning an
    /// attempt: `claim` incremented `attempts`, so
    /// this undoes that increment (`GREATEST(attempts - 1, 0)`) — a job waiting on
    /// the monthly budget comes back with the same attempt count it had before the
    /// claim, so it is never given up for the budget and never stranded (the claim
    /// filter `attempts < max_attempts` would otherwise drop it once the waits
    /// reached the limit). The lock is released; a job that is done or failed is
    /// not resurrected.
    async fn reschedule(&self, id: JobId, run_at: Timestamp) -> Result<(), StoreError> {
        let result = sqlx::query(
            "UPDATE jobs SET
                 run_at = $2,
                 locked_until = NULL,
                 finished_at = NULL,
                 attempts = GREATEST(attempts - 1, 0)
             WHERE id = $1 AND state = 'queued'",
        )
        .bind(id.0)
        .bind(to_db(run_at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(not_found(id));
        }
        Ok(())
    }

    /// Whether any job — in any state — has this unique key. The partial
    /// unique index only covers queued jobs, so this is a plain lookup over all rows.
    async fn seen(&self, unique_key: &str) -> Result<bool, StoreError> {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM jobs WHERE unique_key = $1)")
                .bind(unique_key)
                .fetch_one(&self.pool)
                .await
                .map_err(db)?;
        Ok(exists)
    }

    /// How many jobs of these kinds are due (`run_at <= now`) and not finished:
    /// state `queued` covers due, future and claimed jobs; a retry backing off
    /// into the future is not due yet and does not block the dreaming run, and a
    /// given-up job (`failed`) never runs again.
    async fn queued(&self, kinds: &[JobKind], now: Timestamp) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE state = 'queued' AND kind = ANY($1) AND run_at <= $2",
        )
        .bind(kinds.iter().map(JobKind::as_str).collect::<Vec<_>>())
        .bind(to_db(now))
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(u32::try_from(count).map_err(|_| backend(format!("job count {count} does not fit")))?)
    }

    /// How many jobs of these kinds are unfinished — queued, running or retrying —
    /// and were created at or after `since`: `created_at` is the run time the job
    /// carried when it was queued, so a job queued before `since` does not count
    /// whatever its retry time is. Done and given-up jobs never count.
    async fn queued_since(&self, kinds: &[JobKind], since: Timestamp) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE state = 'queued' AND kind = ANY($1) AND created_at >= $2",
        )
        .bind(kinds.iter().map(JobKind::as_str).collect::<Vec<_>>())
        .bind(to_db(since))
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(u32::try_from(count).map_err(|_| backend(format!("job count {count} does not fit")))?)
    }

    /// How many jobs of these kinds are unfinished: state
    /// `queued` is the unfinished state — due, backing off or claimed — so this
    /// counts them all whatever their `run_at`. Done and failed jobs never count.
    async fn active(&self, kinds: &[JobKind]) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM jobs WHERE state = 'queued' AND kind = ANY($1)",
        )
        .bind(kinds.iter().map(JobKind::as_str).collect::<Vec<_>>())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(u32::try_from(count).map_err(|_| backend(format!("job count {count} does not fit")))?)
    }

    /// The earliest `run_at` **strictly after** `now`, among the unfinished jobs —
    /// state `queued` (due, backing off or claimed); `None` when nothing unfinished
    /// lies ahead. A job with a past `run_at` does not hide the retries behind it.
    async fn earliest_run_at_after(&self, now: Timestamp) -> Result<Option<Timestamp>, StoreError> {
        let row: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT MIN(run_at) FROM jobs WHERE state = 'queued' AND run_at > $1",
        )
        .bind(to_db(now))
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        row.map(from_db).transpose()
    }

    /// The unfinished jobs due at `now` (`run_at <= now`), counted per kind: state
    /// `queued` is the unfinished state.
    async fn due_counts(&self, now: Timestamp) -> Result<Vec<(JobKind, u32)>, StoreError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT kind, COUNT(*) FROM jobs WHERE state = 'queued' AND run_at <= $1 GROUP BY kind",
        )
        .bind(to_db(now))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|(kind, count)| {
                let count =
                    u32::try_from(count).map_err(|_| backend(format!("job count {count}")))?;
                Ok((JobKind(kind), count))
            })
            .collect()
    }

    /// The queue overview: one count row per kind with anything to say — queued is
    /// state `queued` not locked, running is locked past `now`, done and failed
    /// finish from `since` on — and the newest failed jobs, newest first (ties by
    /// id), a given-up job's finish being the time `fail` was given (what it stores).
    async fn overview(
        &self,
        now: Timestamp,
        since: Timestamp,
        failed_limit: u32,
    ) -> Result<JobsOverview, StoreError> {
        let rows: Vec<(String, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT kind,
                    COUNT(*) FILTER (WHERE state = 'queued'
                        AND (locked_until IS NULL OR locked_until <= $1)),
                    COUNT(*) FILTER (WHERE state = 'queued' AND locked_until > $1),
                    COUNT(*) FILTER (WHERE state = 'done' AND finished_at >= $2),
                    COUNT(*) FILTER (WHERE state = 'failed' AND finished_at >= $2)
             FROM jobs GROUP BY kind",
        )
        .bind(to_db(now))
        .bind(to_db(since))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut counts = Vec::new();
        for (kind, queued, running, done, failed) in rows {
            let count = JobCount {
                kind: JobKind(kind),
                queued: count_u32(queued)?,
                running: count_u32(running)?,
                done: count_u32(done)?,
                failed: count_u32(failed)?,
            };
            if count.queued > 0 || count.running > 0 || count.done > 0 || count.failed > 0 {
                counts.push(count);
            }
        }
        counts.sort_by(|a, b| a.kind.as_str().cmp(b.kind.as_str()));
        let rows: Vec<(
            uuid::Uuid,
            String,
            Option<String>,
            i32,
            i32,
            chrono::DateTime<chrono::Utc>,
        )> = sqlx::query_as(
            "SELECT id, kind, last_error, attempts, max_attempts, finished_at
                 FROM jobs
                 WHERE state = 'failed' AND finished_at >= $1
                 ORDER BY finished_at DESC, id ASC
                 LIMIT $2",
        )
        .bind(to_db(since))
        .bind(i64::from(failed_limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut failed = Vec::new();
        for (id, kind, last_error, attempts, max_attempts, finished_at) in rows {
            failed.push(FailedJob {
                id: JobId(id),
                kind: JobKind(kind),
                error: cut_error(last_error.as_deref().unwrap_or("")),
                attempts: u32::try_from(attempts)
                    .map_err(|_| backend(format!("attempts {attempts}")))?,
                max_attempts: u32::try_from(max_attempts)
                    .map_err(|_| backend(format!("max_attempts {max_attempts}")))?,
                at: from_db(finished_at)?,
            });
        }
        Ok(JobsOverview { counts, failed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use letopis_core::job::NewJob;

    /// Enqueues one job of `kind` at `now` and returns its id.
    async fn enqueue_job(
        store: &PgStore,
        kind: JobKind,
        now: Timestamp,
    ) -> letopis_core::ids::JobId {
        store
            .enqueue(NewJob {
                kind,
                payload: serde_json::json!({}),
                run_at: now,
                unique_key: None,
                max_attempts: 3,
            })
            .await
            .unwrap()
            .expect("the job is enqueued")
    }

    /// The due, unfinished count: due jobs count, finished and given-up
    /// ones do not, and a job whose run time is in the future — a backing-off retry —
    /// does not block the dreaming run.
    #[tokio::test]
    async fn queued_counts_only_unfinished_jobs() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let now: Timestamp = "2026-12-09T00:00:00Z".parse().unwrap();
        enqueue_job(&store, JobKind::process_capture(), now).await;
        let check = enqueue_job(&store, JobKind::check_capture(), now).await;
        let other = enqueue_job(&store, JobKind::embed(), now).await;
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], now)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .queued(&[JobKind::process_capture(), JobKind::check_capture()], now)
                .await
                .unwrap(),
            2
        );
        store.complete(check, now).await.unwrap();
        store.fail(other, "given up", now, None).await.unwrap();
        assert_eq!(
            store
                .queued(&[JobKind::check_capture()], now)
                .await
                .unwrap(),
            0
        );
        assert_eq!(store.queued(&[JobKind::embed()], now).await.unwrap(), 0);
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], now)
                .await
                .unwrap(),
            1
        );
        // Claiming keeps the job queued (locked), so it still counts.
        let lease = jiff::SignedDuration::from_mins(5);
        store
            .claim(&[JobKind::process_capture()], now, lease)
            .await
            .unwrap()
            .expect("the capture job is claimable");
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], now)
                .await
                .unwrap(),
            1
        );
        // A job due in the future is not due yet and does not count.
        let later: Timestamp = "2026-12-09T01:00:00Z".parse().unwrap();
        let future = store
            .enqueue(NewJob {
                kind: JobKind::process_capture(),
                payload: serde_json::json!({}),
                run_at: later,
                unique_key: None,
                max_attempts: 3,
            })
            .await
            .unwrap()
            .expect("the future job is enqueued");
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], now)
                .await
                .unwrap(),
            1,
            "a job due in the future does not count"
        );
        // Failing it with a retry time keeps it queued but not due until then.
        store.fail(future, "flaky", now, Some(later)).await.unwrap();
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], now)
                .await
                .unwrap(),
            1,
            "the claimed job counts; the backing-off retry does not"
        );
        assert_eq!(
            store
                .queued(&[JobKind::process_capture()], later)
                .await
                .unwrap(),
            2,
            "both are due at the later time"
        );
    }

    /// The earliest run time **strictly after** `now`: a job whose run time has
    /// passed (a stuck, unhandled one) does not hide the retry behind it, finished
    /// and given-up jobs never count, and an empty ahead is `None`.
    #[tokio::test]
    async fn earliest_run_at_after_looks_strictly_ahead() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let now: Timestamp = "2026-12-09T00:00:00Z".parse().unwrap();
        assert_eq!(
            store.earliest_run_at_after(now).await.unwrap(),
            None,
            "nothing unfinished: None"
        );
        // A job whose run time has passed: not a candidate.
        let stuck = enqueue_job(&store, JobKind::eval(), now).await;
        assert_eq!(
            store.earliest_run_at_after(now).await.unwrap(),
            None,
            "a past run time does not hide the queue"
        );
        // A retry backing off into the future is the next run.
        let later_ts: Timestamp = "2026-12-09T02:00:00Z".parse().unwrap();
        let later = enqueue_job(&store, JobKind::process_capture(), later_ts).await;
        assert_eq!(
            store.earliest_run_at_after(now).await.unwrap(),
            Some(later_ts),
            "the retry strictly after now"
        );
        // A finished job drops out.
        store.complete(later, later_ts).await.unwrap();
        assert_eq!(
            store.earliest_run_at_after(now).await.unwrap(),
            None,
            "a finished job does not count"
        );
        // `due_counts` counts the unfinished due jobs per kind: the stuck one is
        // done now, so only the new eval counts.
        store.complete(stuck, now).await.unwrap();
        let eval_due = enqueue_job(&store, JobKind::eval(), now).await;
        let future = enqueue_job(&store, JobKind::process_capture(), later_ts).await;
        assert_eq!(
            store.due_counts(now).await.unwrap(),
            vec![(JobKind::eval(), 1)],
            "only the due, unfinished job counts"
        );
        store.complete(eval_due, now).await.unwrap();
        assert!(
            store.due_counts(now).await.unwrap().is_empty(),
            "a finished job drops out"
        );
        store.fail(future, "given up", now, None).await.unwrap();
        assert!(
            store.due_counts(now).await.unwrap().is_empty(),
            "a given-up job drops out"
        );
    }

    /// Migration 0034 puts the partial `jobs_finished` index on the finished jobs,
    /// so the overview's done/failed counts and failed list scan it instead of the
    /// whole table. Needs LETOPIS_TEST_DATABASE_URL; without it the test prints
    /// "skipped" and passes.
    #[tokio::test]
    async fn migration_0034_creates_the_jobs_finished_index() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let found: Option<String> = sqlx::query_scalar(
            "SELECT indexdef FROM pg_indexes WHERE tablename = 'jobs' AND indexname = 'jobs_finished'",
        )
        .fetch_optional(&store.pool)
        .await
        .unwrap();
        let def = found.expect("migration 0034 did not create jobs_finished on jobs");
        assert!(
            def.contains("finished_at"),
            "the index is on finished_at: {def}"
        );
        assert!(def.contains("WHERE"), "the index is partial: {def}");
        assert!(
            def.contains("'done'"),
            "the partial clause keeps done: {def}"
        );
        assert!(
            def.contains("'failed'"),
            "the partial clause keeps failed: {def}"
        );
    }

    /// Migration 0039 puts the plain `jobs_unique_key` index on the unique key, so
    /// `seen` and the unprocessed-capture rule find a key across every state without
    /// scanning the whole jobs table. Needs LETOPIS_TEST_DATABASE_URL; without it the
    /// test prints "skipped" and passes.
    #[tokio::test]
    async fn migration_0039_creates_the_jobs_unique_key_index() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let found: Option<String> = sqlx::query_scalar(
            "SELECT indexdef FROM pg_indexes WHERE tablename = 'jobs' AND indexname = 'jobs_unique_key'",
        )
        .fetch_optional(&store.pool)
        .await
        .unwrap();
        let def = found.expect("migration 0039 did not create jobs_unique_key on jobs");
        assert!(
            def.contains("unique_key"),
            "the index is on unique_key: {def}"
        );
        assert!(
            !def.contains("WHERE"),
            "the index is plain, not partial: {def}"
        );
    }
}
