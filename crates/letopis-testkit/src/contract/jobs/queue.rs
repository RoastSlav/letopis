//! Contract: the running of jobs — enqueue, claim, retry, and the queue counts.

use super::{LEASE, job};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::job::JobKind;

/// A job is claimed once, with its payload and attempt count, and completing it ends it.
pub async fn enqueue_claim_complete(s: &impl FullStore) {
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-08T10:00:00Z", None, 3))
        .await
        .unwrap();
    let id = id.expect("enqueued");
    let now = ts("2026-12-08T10:00:00Z");
    let j = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("due job");
    assert_eq!(j.id, id);
    assert_eq!(j.payload, serde_json::json!({"n": 1}));
    assert_eq!(j.attempt, 1);
    assert_eq!(j.max_attempts, 3);
    assert!(
        s.claim(&[JobKind::tidy()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "leased"
    );
    s.complete(id, now).await.unwrap();
    let later = ts("2026-12-08T11:00:00Z");
    assert!(
        s.claim(&[JobKind::tidy()], later, LEASE)
            .await
            .unwrap()
            .is_none(),
        "finished"
    );
}

/// A unique key blocks a second job while the first is queued, not after it finished.
pub async fn unique_key_while_queued(s: &impl FullStore) {
    let k = Some("morning:2026-12-09");
    let first = s
        .enqueue(job(JobKind::morning(), "2026-12-09T07:00:00Z", k, 3))
        .await
        .unwrap();
    assert!(first.is_some());
    let again = s
        .enqueue(job(JobKind::morning(), "2026-12-09T07:00:00Z", k, 3))
        .await
        .unwrap();
    assert!(again.is_none());
    let now = ts("2026-12-09T07:00:00Z");
    let j = s
        .claim(&[JobKind::morning()], now, LEASE)
        .await
        .unwrap()
        .unwrap();
    s.complete(j.id, now).await.unwrap();
    let after = s
        .enqueue(job(JobKind::morning(), "2026-12-10T07:00:00Z", k, 3))
        .await
        .unwrap();
    assert!(
        after.is_some(),
        "the key is free again once the job finished"
    );
}

/// Only due jobs of the asked kinds are claimed, earliest first; an expired lease frees a job.
pub async fn claim_respects_time_kind_and_lease(s: &impl FullStore) {
    s.enqueue(job(JobKind::tidy(), "2026-12-08T12:00:00Z", None, 3))
        .await
        .unwrap();
    let early = s
        .enqueue(job(JobKind::embed(), "2026-12-08T09:00:00Z", None, 3))
        .await
        .unwrap();
    let late = s
        .enqueue(job(JobKind::embed(), "2026-12-08T09:30:00Z", None, 3))
        .await
        .unwrap();
    let now = ts("2026-12-08T10:00:00Z");
    assert!(
        s.claim(&[JobKind::tidy()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "not due yet"
    );
    let a = s
        .claim(&[JobKind::embed(), JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(a.id), early, "earliest run_at first");
    let b = s
        .claim(&[JobKind::embed()], now, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(b.id), late);
    // The worker that held `a` died: after the lease it can be claimed again.
    let after_lease = ts("2026-12-08T10:06:00Z");
    let again = s
        .claim(&[JobKind::embed()], after_lease, LEASE)
        .await
        .unwrap()
        .unwrap();
    assert!(again.id == a.id || again.id == b.id);
    assert_eq!(again.attempt, 2);
}

/// A failure with a retry time runs again then; it is given up after `max_attempts` or when no
/// retry is asked for.
pub async fn retry_and_give_up(s: &impl FullStore) {
    s.enqueue(job(
        JobKind::process_capture(),
        "2026-12-08T10:00:00Z",
        None,
        2,
    ))
    .await
    .unwrap();
    let kinds = [JobKind::process_capture()];
    let t0 = ts("2026-12-08T10:00:00Z");
    let j = s.claim(&kinds, t0, LEASE).await.unwrap().unwrap();
    s.fail(j.id, "model down", t0, Some(ts("2026-12-08T10:10:00Z")))
        .await
        .unwrap();
    assert!(
        s.claim(&kinds, ts("2026-12-08T10:05:00Z"), LEASE)
            .await
            .unwrap()
            .is_none()
    );
    let j = s
        .claim(&kinds, ts("2026-12-08T10:10:00Z"), LEASE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(j.attempt, 2);
    s.fail(
        j.id,
        "still down",
        ts("2026-12-08T10:10:00Z"),
        Some(ts("2026-12-08T10:20:00Z")),
    )
    .await
    .unwrap();
    assert!(
        s.claim(&kinds, ts("2026-12-08T11:00:00Z"), LEASE)
            .await
            .unwrap()
            .is_none(),
        "max_attempts used up"
    );

    s.enqueue(job(JobKind::tidy(), "2026-12-08T10:00:00Z", None, 5))
        .await
        .unwrap();
    let j = s
        .claim(&[JobKind::tidy()], t0, LEASE)
        .await
        .unwrap()
        .unwrap();
    s.fail(j.id, "bad payload", t0, None).await.unwrap();
    assert!(
        s.claim(&[JobKind::tidy()], ts("2026-12-08T12:00:00Z"), LEASE)
            .await
            .unwrap()
            .is_none()
    );
}

/// The dream lane: two workers with disjoint kind lists never run the same
/// job. Claiming one kind never returns the other's job, and that job stays queued for
/// the worker that does claim it — so the main lane skips the dream kinds and the dream
/// lane skips the interactive ones.
pub async fn claim_kind_filter_keeps_lanes_disjoint(s: &impl FullStore) {
    let now = ts("2026-12-09T01:00:00Z");
    let dream = s
        .enqueue(job(
            JobKind::dream(),
            "2026-12-09T01:00:00Z",
            Some("dream:2026-12-09"),
            3,
        ))
        .await
        .unwrap()
        .expect("the dream job enqueues");
    let capture = s
        .enqueue(job(
            JobKind::process_capture(),
            "2026-12-09T01:00:00Z",
            None,
            3,
        ))
        .await
        .unwrap()
        .expect("the capture job enqueues");
    // The main lane claims its kind; the dream job is not its to take.
    let main = s
        .claim(&[JobKind::process_capture()], now, LEASE)
        .await
        .unwrap()
        .expect("the capture job is claimed by the main lane");
    assert_eq!(main.id, capture);
    assert!(
        s.claim(&[JobKind::process_capture()], now, LEASE)
            .await
            .unwrap()
            .is_none(),
        "the dream job is not the main lane's to claim"
    );
    // The dream lane claims the dream job, and the capture is already taken.
    let dream_job = s
        .claim(&[JobKind::dream(), JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("the dream job is claimed by the dream lane");
    assert_eq!(dream_job.id, dream);
}

/// `queued` counts due, unfinished jobs only: a job whose run time is in
/// the future — a backing-off retry, a scheduled job — does not hold up the dreaming
/// run; a finished one never does.
pub async fn queued_counts_only_due_jobs(s: &impl FullStore) {
    let kinds = [JobKind::process_capture()];
    let now = ts("2026-12-09T00:00:00Z");
    let later = ts("2026-12-09T01:00:00Z");
    assert_eq!(s.queued(&kinds, now).await.unwrap(), 0, "an empty queue");
    s.enqueue(job(
        JobKind::process_capture(),
        "2026-12-09T01:00:00Z",
        None,
        3,
    ))
    .await
    .unwrap();
    assert_eq!(
        s.queued(&kinds, now).await.unwrap(),
        0,
        "a job due in the future does not count"
    );
    s.enqueue(job(
        JobKind::process_capture(),
        "2026-12-09T00:00:00Z",
        None,
        3,
    ))
    .await
    .unwrap();
    assert_eq!(s.queued(&kinds, now).await.unwrap(), 1, "a due job counts");
    assert_eq!(
        s.queued(&kinds, later).await.unwrap(),
        2,
        "both are due at the later time"
    );
    // A finished job does not count, whatever the time.
    let due = s
        .claim(&kinds, now, LEASE)
        .await
        .unwrap()
        .expect("the due job");
    s.complete(due.id, now).await.unwrap();
    assert_eq!(
        s.queued(&kinds, later).await.unwrap(),
        1,
        "the finished job does not count"
    );
}

/// `queued_since` counts the **unfinished** jobs of the kinds — queued, running or
/// retrying — created at or after `since`: a job queued before `since` does not
/// count whatever its retry time is (its `created_at` stays), a retry backing off
/// still counts, and a finished one never does.
pub async fn queued_since_counts_unfinished_created_after(s: &impl FullStore) {
    let kinds = [JobKind::proposal_card()];
    let midnight = ts("2026-12-09T00:00:00Z");
    assert_eq!(
        s.queued_since(&kinds, midnight).await.unwrap(),
        0,
        "an empty queue"
    );
    // Queued before `since`: does not count, whatever its run time.
    s.enqueue(job(
        JobKind::proposal_card(),
        "2026-12-08T23:00:00Z",
        None,
        3,
    ))
    .await
    .unwrap();
    // Queued after `since`: counts. Another kind's jobs are not this kind's.
    s.enqueue(job(
        JobKind::proposal_card(),
        "2026-12-09T08:00:00Z",
        None,
        3,
    ))
    .await
    .unwrap();
    s.enqueue(job(JobKind::dream(), "2026-12-09T08:00:00Z", None, 3))
        .await
        .unwrap();
    assert_eq!(
        s.queued_since(&kinds, midnight).await.unwrap(),
        1,
        "only today's card job counts"
    );
    // A retry backing off keeps its creation time: the job still counts.
    let early = s
        .claim(&kinds, ts("2026-12-09T08:00:00Z"), LEASE)
        .await
        .unwrap()
        .expect("the earliest job");
    s.fail(early.id, "given up", ts("2026-12-09T08:00:00Z"), None)
        .await
        .unwrap();
    let today = s
        .claim(&kinds, ts("2026-12-09T08:00:00Z"), LEASE)
        .await
        .unwrap()
        .expect("today's job");
    s.fail(
        today.id,
        "down",
        ts("2026-12-09T08:00:00Z"),
        Some(ts("2026-12-09T09:00:00Z")),
    )
    .await
    .unwrap();
    assert_eq!(
        s.queued_since(&kinds, midnight).await.unwrap(),
        1,
        "a retrying job still counts"
    );
    // Finishing it takes it out.
    let again = s
        .claim(&kinds, ts("2026-12-09T09:00:00Z"), LEASE)
        .await
        .unwrap()
        .expect("the retry");
    s.complete(again.id, ts("2026-12-09T09:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        s.queued_since(&kinds, midnight).await.unwrap(),
        0,
        "a finished job does not count"
    );
}

/// A given-up job finishes at the time `fail` was given: a job whose `run_at`
/// is two days old, failed now, lands in the failures of the last 24 hours — a late
/// failure is not lost to the age of its run time. The only failure in the store is
/// the one given up, so the overview can only show it through `finished_at`.
pub async fn a_given_up_job_finishes_at_the_time_given(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-07T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    s.fail(id, "given up", now, None).await.unwrap();
    let since = now
        .checked_sub(jiff::SignedDuration::from_hours(24))
        .unwrap();
    let overview = s.overview(now, since, 5).await.unwrap();
    assert_eq!(
        overview.total(|c| c.failed),
        1,
        "the late failure is in the last 24 hours, whatever the job's run time"
    );
    let failed = &overview.failed[0];
    assert_eq!(failed.id, id);
    assert_eq!(
        failed.at, now,
        "the finish is the time `fail` was given, not the run_at two days ago"
    );
}
