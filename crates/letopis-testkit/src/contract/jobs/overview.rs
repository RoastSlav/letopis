//! Contract: the queue overview — the per-kind counts and the failed list.

use super::{LEASE, job};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::job::{FailedJob, JobCount, JobKind};

/// The overview counts the four states: a claimed job is running, a completed
/// one done, a given-up one failed and the rest queued — one row per kind that
/// has anything to say.
pub async fn overview_counts_queued_running_done_and_failed(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    // Three capture jobs at distinct run times, so the claim order is pinned.
    let p1 = s
        .enqueue(job(
            JobKind::process_capture(),
            "2026-12-09T00:00:00Z",
            None,
            3,
        ))
        .await
        .unwrap()
        .expect("enqueued");
    let p2 = s
        .enqueue(job(
            JobKind::process_capture(),
            "2026-12-09T00:01:00Z",
            None,
            3,
        ))
        .await
        .unwrap()
        .expect("enqueued");
    let p3 = s
        .enqueue(job(
            JobKind::process_capture(),
            "2026-12-09T00:02:00Z",
            None,
            3,
        ))
        .await
        .unwrap()
        .expect("enqueued");
    s.enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap();
    s.enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap();
    // Claim the earliest capture job: it is the one running.
    let running = s
        .claim(&[JobKind::process_capture()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(running.id, p1, "the earliest job is claimed");
    // Complete one, give one up: done and failed. The tidy jobs stay queued.
    s.complete(p2, now).await.unwrap();
    // The give-up instant differs from the job's `run_at` (00:02), so the stamp is
    // pinned to the instant `fail` was given.
    s.fail(p3, "given up", now, None).await.unwrap();
    let overview = s
        .overview(now, ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    assert_eq!(
        overview.counts,
        vec![
            JobCount {
                kind: JobKind::process_capture(),
                queued: 0,
                running: 1,
                done: 1,
                failed: 1,
            },
            JobCount {
                kind: JobKind::tidy(),
                queued: 2,
                running: 0,
                done: 0,
                failed: 0,
            },
        ]
    );
    // The given-up job is listed, its finish being the time `fail` was given.
    assert_eq!(
        overview.failed,
        vec![FailedJob {
            id: p3,
            kind: JobKind::process_capture(),
            error: "given up".to_string(),
            attempts: 0,
            max_attempts: 3,
            at: now,
        }]
    );
    assert_eq!(overview.total(|c| c.queued), 2, "the queued total");
}

/// A failure with a retry time and attempts left is a queued job backing off,
/// not a failure: it counts as queued and never enters the failed list.
pub async fn overview_counts_a_retrying_job_as_queued_not_failed(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    let j = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(j.id, id);
    s.fail(id, "flaky", now, Some(ts("2026-12-09T01:00:00Z")))
        .await
        .unwrap();
    let overview = s
        .overview(now, ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    assert_eq!(
        overview.counts,
        vec![JobCount {
            kind: JobKind::tidy(),
            queued: 1,
            running: 0,
            done: 0,
            failed: 0,
        }],
        "the retry counts as queued"
    );
    assert!(overview.failed.is_empty(), "a retry is not a failure");
}

/// A retry whose attempts are used up is given up: failed, listed, and its finish is
/// the time `fail` was given — not the retry time.
pub async fn an_exhausted_retry_is_failed(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    // max_attempts 1: the claim uses the attempt up, so the retry failure gives up.
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 1))
        .await
        .unwrap()
        .expect("enqueued");
    let j = s
        .claim(&[JobKind::tidy()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(j.id, id);
    // The give-up instant differs from the job's `run_at` (00:00), so the exhausted
    // branch is pinned to the instant `fail` was given, not to the run time.
    s.fail(
        id,
        "out of attempts",
        ts("2026-12-09T00:30:00Z"),
        Some(ts("2026-12-09T01:00:00Z")),
    )
    .await
    .unwrap();
    let overview = s
        .overview(now, ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    assert_eq!(
        overview.counts,
        vec![JobCount {
            kind: JobKind::tidy(),
            queued: 0,
            running: 0,
            done: 0,
            failed: 1,
        }],
        "the exhausted retry is failed"
    );
    assert_eq!(
        overview.failed,
        vec![FailedJob {
            id,
            kind: JobKind::tidy(),
            error: "out of attempts".to_string(),
            attempts: 1,
            max_attempts: 1,
            at: ts("2026-12-09T00:30:00Z"),
        }],
        "the finish is the time `fail` was given"
    );
}

/// A job done or failed before `since` is not counted and not listed — a
/// failure from last month does not shout forever — while queued and running
/// jobs are always counted, whatever their age. A kind whose every job is an
/// old finish has no row at all.
pub async fn overview_hides_old_finishes(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    let since = ts("2026-12-08T00:00:00Z");
    // Done before `since`: not counted.
    let done = s
        .enqueue(job(JobKind::tidy(), "2026-12-07T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    s.complete(done, ts("2026-12-07T12:00:00Z")).await.unwrap();
    // Failed before `since`: its finish — the time `fail` was given — is before
    // `since` too: not counted, not listed.
    let failed = s
        .enqueue(job(JobKind::tidy(), "2026-12-07T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    s.fail(failed, "old", ts("2026-12-07T12:00:00Z"), None)
        .await
        .unwrap();
    // Queued and running are always counted, whatever their age.
    let running = s
        .enqueue(job(JobKind::embed(), "2026-12-07T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    let j = s
        .claim(&[JobKind::embed()], now, LEASE)
        .await
        .unwrap()
        .expect("due");
    assert_eq!(j.id, running, "the only unfinished job is claimed");
    s.enqueue(job(JobKind::embed(), "2026-12-07T01:00:00Z", None, 3))
        .await
        .unwrap();
    let overview = s.overview(now, since, 5).await.unwrap();
    assert_eq!(
        overview.counts,
        vec![JobCount {
            kind: JobKind::embed(),
            queued: 1,
            running: 1,
            done: 0,
            failed: 0,
        }],
        "the old finishes do not count and the tidy kind has no row"
    );
    assert!(overview.failed.is_empty(), "an old failure is hidden");
}

/// The failed list holds the newest `failed_limit` failures finished at or
/// after `since`, newest first, with the error text: three failures, limit two.
pub async fn overview_lists_failed_newest_first_with_the_error_and_the_limit(s: &impl FullStore) {
    let now = ts("2026-12-09T03:00:00Z");
    let since = ts("2026-12-01T00:00:00Z");
    // Three failures given at distinct times, none of them the job's `run_at`, so
    // every finish is pinned to the instant `fail` was given.
    let first = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    let second = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T01:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    let third = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T02:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    s.fail(first, "first", ts("2026-12-09T00:30:00Z"), None)
        .await
        .unwrap();
    s.fail(second, "second", ts("2026-12-09T01:30:00Z"), None)
        .await
        .unwrap();
    s.fail(third, "third", ts("2026-12-09T02:30:00Z"), None)
        .await
        .unwrap();
    let overview = s.overview(now, since, 2).await.unwrap();
    assert_eq!(
        overview.counts,
        vec![JobCount {
            kind: JobKind::tidy(),
            queued: 0,
            running: 0,
            done: 0,
            failed: 3,
        }],
        "all three count"
    );
    assert_eq!(
        overview.failed,
        vec![
            FailedJob {
                id: third,
                kind: JobKind::tidy(),
                error: "third".to_string(),
                attempts: 0,
                max_attempts: 3,
                at: ts("2026-12-09T02:30:00Z"),
            },
            FailedJob {
                id: second,
                kind: JobKind::tidy(),
                error: "second".to_string(),
                attempts: 0,
                max_attempts: 3,
                at: ts("2026-12-09T01:30:00Z"),
            },
        ],
        "the two newest, newest first; the oldest is cut"
    );
}

/// A long error is cut to 500 characters — by characters, not bytes.
pub async fn overview_cuts_a_long_error_to_500_characters(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    let id = s
        .enqueue(job(JobKind::tidy(), "2026-12-09T00:00:00Z", None, 3))
        .await
        .unwrap()
        .expect("enqueued");
    s.fail(id, &"é".repeat(600), now, None).await.unwrap();
    let overview = s
        .overview(now, ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    let error = overview
        .failed
        .first()
        .expect("the failure is listed")
        .error
        .clone();
    assert_eq!(error, "é".repeat(500), "cut to 500 characters");
}

/// An empty queue has an empty overview: no count rows, no failed jobs, and a
/// zero total for every facet.
pub async fn overview_is_empty_for_an_empty_queue(s: &impl FullStore) {
    let overview = s
        .overview(ts("2026-12-09T00:00:00Z"), ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    assert!(overview.counts.is_empty(), "no count rows");
    assert!(overview.failed.is_empty(), "no failed jobs");
    assert_eq!(
        overview.total(|c| c.queued + c.running + c.done + c.failed),
        0
    );
}

/// The count rows are sorted by kind name, whatever order the kinds were
/// enqueued in.
pub async fn overview_counts_are_sorted_by_kind(s: &impl FullStore) {
    let now = ts("2026-12-09T00:00:00Z");
    // Enqueued in no alphabetical order: one job of each kind.
    for kind in [
        JobKind::tidy(),
        JobKind::embed(),
        JobKind::morning(),
        JobKind::check_capture(),
    ] {
        s.enqueue(job(kind, "2026-12-09T00:00:00Z", None, 3))
            .await
            .unwrap();
    }
    let overview = s
        .overview(now, ts("2026-12-01T00:00:00Z"), 5)
        .await
        .unwrap();
    let kinds: Vec<&str> = overview.counts.iter().map(|c| c.kind.as_str()).collect();
    assert_eq!(kinds, vec!["check_capture", "embed", "morning", "tidy"]);
}
