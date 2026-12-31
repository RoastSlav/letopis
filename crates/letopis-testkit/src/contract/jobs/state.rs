//! Contract: the queue's bookkeeping — `seen`, `reschedule` and `active`.

use super::{LEASE, job};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::error::StoreError;
use letopis_core::job::JobKind;

/// `seen` is false before the enqueue and true for any job with the key afterwards —
/// queued, claimed, done or given up (the scheduler must not re-enqueue a
/// daily job once it has run, and `enqueue`'s own key check only covers live jobs).
pub async fn seen_across_states(s: &impl FullStore) {
    let key = "tidy:2026-12-09";
    assert!(!s.seen(key).await.unwrap(), "nothing with the key yet");
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T02:00:00Z", Some(key), 3))
        .await
        .unwrap()
        .expect("enqueued");
    assert!(s.seen(key).await.unwrap(), "queued");
    let now = ts("2026-12-09T02:00:00Z");
    let j = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(j.id, id);
    assert!(s.seen(key).await.unwrap(), "claimed");
    s.complete(id, now).await.unwrap();
    assert!(s.seen(key).await.unwrap(), "still seen after complete");
    assert!(
        s.enqueue(job(JobKind::tidy(), "2026-12-10T02:00:00Z", Some(key), 3))
            .await
            .unwrap()
            .is_some(),
        "the key is free for a new job once the old one finished"
    );

    // A given-up job stays seen too.
    let given_up = "check:2026-12-09";
    s.enqueue(job(
        JobKind::check_capture(),
        "2026-12-09T02:00:00Z",
        Some(given_up),
        1,
    ))
    .await
    .unwrap();
    let j = s
        .claim(&[JobKind::check_capture()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    s.fail(j.id, "given up", now, None).await.unwrap();
    assert!(s.seen(given_up).await.unwrap(), "still seen after fail");
}

/// Reschedule puts a claimed job back into the
/// queue at `run_at` and **undoes the claim's attempt increment**, so the attempt
/// count is back to its pre-claim value — a job waiting on the monthly budget never
/// burns an attempt and is never stranded (the claim filter `attempts <
/// max_attempts` would drop it once the waits reached the limit). The job is not
/// claimable before `run_at`. A finished job is not resurrected.
pub async fn reschedule_leaves_attempts_alone(s: &impl FullStore) {
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-08T10:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    let now = ts("2026-12-08T10:00:00Z");
    let claimed = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("the due job");
    assert_eq!(claimed.id, id);
    assert_eq!(claimed.attempt, 1, "the claim incremented 0 → 1");

    // Rescheduled an hour later: the lock is released and the claim's increment is
    // undone, so the attempt count is back to its pre-claim value (0).
    let later = ts("2026-12-08T11:00:00Z");
    s.reschedule(claimed.id, later).await.unwrap();

    // Not due yet: nothing is claimable before `later`.
    let before = ts("2026-12-08T10:59:59Z");
    assert!(
        s.claim(&[JobKind::tidy()], before, LEASE)
            .await
            .unwrap()
            .is_none(),
        "not due until the wait is over"
    );

    // Due: claimable again — the attempt count is back to 1, the value it had on
    // the first claim: reschedule undid the increment (1 → 0), then the claim
    // re-added it (0 → 1). Had reschedule left it at 1, this would be 2; and had
    // the waits gone on to `max_attempts`, the claim filter would have stranded
    // the job for good.
    let again = s
        .claim(&[JobKind::tidy()], later, LEASE)
        .await
        .unwrap()
        .expect("due after the wait");
    assert_eq!(again.attempt, 1, "reschedule undid the claim's increment");

    // A finished job is not resurrected.
    s.complete(again.id, later).await.unwrap();
    let err = s.reschedule(again.id, later).await.unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)), "{err}");
}

/// `active` counts the **unfinished** jobs of the kinds: a due
/// job, a job backing off into the future and a claimed (running) job all count;
/// a done or given-up job never does, and another kind's jobs are not this
/// kind's. This pins what the one-at-a-time guard sees on every store — the
/// `/eval` refusal must not depend on which store is behind it.
pub async fn active_counts_queued_and_running(s: &impl FullStore) {
    let kinds = [JobKind::tidy()];
    let now = ts("2026-12-09T00:00:00Z");
    assert_eq!(s.active(&kinds).await.unwrap(), 0, "an empty queue");
    // A due job counts.
    s.enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap();
    assert_eq!(s.active(&kinds).await.unwrap(), 1, "a due job counts");
    // A job backing off into the future counts too — it will run again.
    s.enqueue(job(JobKind::tidy(), "2026-12-09T01:00:00Z", None, 3))
        .await
        .unwrap();
    assert_eq!(
        s.active(&kinds).await.unwrap(),
        2,
        "a future-due job counts (queued)"
    );
    // Another kind's jobs are not this kind's.
    s.enqueue(job(JobKind::dream(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap();
    assert_eq!(
        s.active(&kinds).await.unwrap(),
        2,
        "another kind does not count"
    );
    // A claimed (running) job still counts.
    let claimed = s
        .claim(&kinds, now, LEASE)
        .await
        .unwrap()
        .expect("the due job");
    assert_eq!(
        s.active(&kinds).await.unwrap(),
        2,
        "a running job counts (M2.10-b fix 3)"
    );
    // Completing it takes it out; giving another up does the same.
    s.complete(claimed.id, now).await.unwrap();
    assert_eq!(
        s.active(&kinds).await.unwrap(),
        1,
        "a done job does not count"
    );
    s.enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap();
    let doomed = s
        .claim(&kinds, now, LEASE)
        .await
        .unwrap()
        .expect("the new due job");
    s.fail(doomed.id, "given up", now, None).await.unwrap();
    assert_eq!(
        s.active(&kinds).await.unwrap(),
        1,
        "a given-up job does not count"
    );
}

/// A job whose last attempt died is given up once its lease has ended: a
/// crash mid-run leaves it queued or locked with `attempts = max_attempts`, a claim
/// never takes it again, `seen` is true and nothing reports it — until `claim`, once
/// the lease has ended, marks it given up with the error "the last attempt did not
/// finish", in the state and columns a normal give-up uses, except `finished_at`,
/// which is the time `claim` runs at. A job whose lease still runs is not touched.
pub async fn a_job_whose_last_attempt_died_is_given_up(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    s.enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 1))
        .await
        .unwrap()
        .expect("enqueued");
    // The last attempt: claimed, and the worker dies mid-run.
    let died = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(died.attempt, 1, "the claim used the only attempt");
    // A claim while the lease still runs takes nothing and leaves the job alone.
    assert!(
        s.claim(&[JobKind::tidy()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "the dead job is never claimed again"
    );
    let running = s.overview(now, now, 10).await.unwrap();
    assert_eq!(
        running.total(|c| c.running),
        1,
        "the job still runs: its lease is untouched"
    );
    assert_eq!(running.total(|c| c.failed), 0, "nothing is given up yet");
    // Once the lease has ended, the next claim gives it up. The failures list is
    // read from a `since` after the dead run's own `run_at`: the give-up is stamped
    // at the claim's time, so it is in the list whatever the dead run carried.
    let after = ts("2026-12-09T00:05:01Z");
    assert!(
        s.claim(&[JobKind::tidy()], after, LEASE)
            .await
            .unwrap()
            .is_none(),
        "nothing is claimable"
    );
    let given_up = s
        .overview(after, ts("2026-12-09T00:00:01Z"), 10)
        .await
        .unwrap();
    assert_eq!(
        given_up.total(|c| c.failed),
        1,
        "the dead job is given up, among the failed"
    );
    assert_eq!(given_up.total(|c| c.running), 0, "the lease is released");
    let failed = &given_up.failed[0];
    assert_eq!(failed.id, died.id);
    assert_eq!(failed.error, "the last attempt did not finish");
    assert_eq!(failed.attempts, 1);
    assert_eq!(failed.max_attempts, 1);
    assert_eq!(
        failed.at, after,
        "the give-up is stamped at the claim's time"
    );
}

/// A job given up after a long downtime is still visible: it died three
/// days before the claim, and the failures of the last 24 hours before the claim —
/// the window `/status` counts — contain it. The give-up is stamped at the claim's
/// time, not at the dead run's old `run_at`.
pub async fn a_given_up_job_after_a_long_downtime_stays_visible(s: &impl FullStore) {
    let died_at = ts("2026-12-06T00:00:00Z");
    s.enqueue(job(JobKind::tidy(), "2026-12-06T00:00:00Z", None, 1))
        .await
        .unwrap()
        .expect("enqueued");
    // The last attempt, mid-run when the worker died; the lease ends within
    // minutes, long before the next claim.
    let died = s
        .claim(&[JobKind::tidy()], died_at, LEASE)
        .await
        .unwrap()
        .expect("due");
    // Three days later, claim again: the lease ended, the job is given up.
    let claim_at = ts("2026-12-09T00:00:00Z");
    assert!(
        s.claim(&[JobKind::tidy()], claim_at, LEASE)
            .await
            .unwrap()
            .is_none(),
        "nothing is claimable"
    );
    let since = claim_at
        .checked_sub(jiff::SignedDuration::from_hours(24))
        .unwrap();
    let overview = s.overview(claim_at, since, 10).await.unwrap();
    assert_eq!(
        overview.total(|c| c.failed),
        1,
        "the dead job is in the last 24 hours' failures, not lost to the downtime"
    );
    let failed = &overview.failed[0];
    assert_eq!(failed.id, died.id);
    assert_eq!(failed.error, "the last attempt did not finish");
    assert_eq!(
        failed.at, claim_at,
        "the give-up is stamped at the claim's time"
    );
}

/// `earliest_run_at_after` looks **strictly ahead**: a job whose run time has
/// passed (one no lane handles) does not hide the retry behind it, and a finished
/// or given-up job never counts. The sim's `until` walk reads it to know the next
/// time a queued job will run, so the clock can jump straight there.
pub async fn earliest_run_at_after_looks_strictly_ahead(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    assert_eq!(
        s.earliest_run_at_after(now).await.unwrap(),
        None,
        "an empty queue"
    );
    // A stuck job — a past run time no lane claims — is not ahead.
    s.enqueue(job(JobKind::eval(), "2026-12-08T22:00:00Z", None, 3))
        .await
        .unwrap();
    assert_eq!(
        s.earliest_run_at_after(now).await.unwrap(),
        None,
        "a past run time is not ahead"
    );
    // A retry backing off into the future is the next run.
    let retry = s
        .enqueue(job(
            JobKind::process_capture(),
            "2026-12-09T00:00:30Z",
            None,
            3,
        ))
        .await
        .unwrap()
        .expect("enqueued");
    assert_eq!(
        s.earliest_run_at_after(now).await.unwrap(),
        Some(ts("2026-12-09T00:00:30Z")),
        "the retry strictly after now"
    );
    // A finished job drops out.
    s.complete(retry, now).await.unwrap();
    assert_eq!(
        s.earliest_run_at_after(now).await.unwrap(),
        None,
        "a finished job does not count"
    );
    s.enqueue(job(JobKind::tidy(), "2026-12-09T01:00:00Z", None, 1))
        .await
        .unwrap();
    assert_eq!(
        s.earliest_run_at_after(now).await.unwrap(),
        Some(ts("2026-12-09T01:00:00Z")),
        "the future job is ahead"
    );
}
