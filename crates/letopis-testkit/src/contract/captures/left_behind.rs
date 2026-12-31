//! The left-behind captures contract: what `unprocessed_captures`
//! finds, by state only.

use super::FullStore;
use crate::fixtures::{text_capture, ts};
use letopis_core::capture::CaptureStatus;

/// The captures never processed, found by state only: `Pending`, not
/// `Import`, and no job ever seen with their key. A capture saved without a job
/// is found — whatever its age; one whose job is queued, done or given up is
/// not; an imported one and a `Filed` one are not. The job-bearing captures are
/// saved one at a time and claimed while each is the only due job, and the
/// claimed payload names the capture, so a claim cannot take another's job —
/// the setup cannot give the expected values another way. Oldest first, bounded
/// by `limit` (0 means no limit), and the bounded read keeps the oldest.
pub async fn unprocessed_captures_are_found_by_state(s: &impl FullStore) {
    use letopis_core::capture::{CaptureSource, capture_job_key};
    use letopis_core::job::{CapturePayload, JobKind};
    use letopis_core::ports::CaptureJob;

    let job = |run_at: jiff::Timestamp| CaptureJob {
        source: None,
        source_turns: None,
        run_at,
        max_attempts: 3,
    };
    // Found: pending, not imported, no job ever — and age does not matter:
    // said in 2020, saved now, still left behind.
    let left = s
        .save_capture(
            text_capture("left behind", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
        )
        .await
        .unwrap();
    let old = s
        .save_capture(
            text_capture("an old one", ts("2020-01-01T00:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
        )
        .await
        .unwrap();
    // Not found: imported — the importer files its own way, no job by design.
    let mut imported = text_capture("imported", ts("2026-12-08T09:00:00Z"));
    imported.source = CaptureSource::Import;
    s.save_capture(imported, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    // Not found: `Filed` — the status alone excludes it, whatever its job.
    let filed = s
        .save_capture(
            text_capture("filed", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
        )
        .await
        .unwrap();
    s.set_capture_status(
        filed.id,
        CaptureStatus::Filed,
        None,
        ts("2026-12-08T09:02:00Z"),
    )
    .await
    .unwrap();
    // Not found: its job ran and finished. Claimed while it is the only due
    // job, then completed; the payload names the capture.
    let done = s
        .save_capture_queued(
            text_capture("has a done job", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
            job(ts("2026-12-08T09:00:01Z")),
        )
        .await
        .unwrap();
    let claimed = s
        .claim(
            &[JobKind::process_capture()],
            ts("2026-12-08T09:00:01Z"),
            jiff::SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("the done job is due and claimable");
    let payload: CapturePayload = serde_json::from_value(claimed.payload.clone()).unwrap();
    assert_eq!(
        payload.capture, done.id,
        "the claim took the done capture's job"
    );
    s.complete(claimed.id, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    // Not found: its job was given up — tried, and it has its own error.
    let given_up = s
        .save_capture_queued(
            text_capture("has a given-up job", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
            job(ts("2026-12-08T09:00:02Z")),
        )
        .await
        .unwrap();
    let claimed = s
        .claim(
            &[JobKind::process_capture()],
            ts("2026-12-08T09:00:02Z"),
            jiff::SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("the given-up job is due and claimable");
    let payload: CapturePayload = serde_json::from_value(claimed.payload.clone()).unwrap();
    assert_eq!(
        payload.capture, given_up.id,
        "the claim took the given-up capture's job"
    );
    s.fail(claimed.id, "model down", ts("2026-12-08T09:00:02Z"), None)
        .await
        .unwrap();
    // Not found: its job is still queued — its run_at is ahead of every claim
    // above, so nothing claimed it.
    let queued = s
        .save_capture_queued(
            text_capture("has a queued job", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
            job(ts("2026-12-08T09:05:00Z")),
        )
        .await
        .unwrap();
    // Every job-bearing capture's key is seen, whatever the job's state; the
    // found ones have no job at all.
    assert!(s.seen(&capture_job_key(queued.id)).await.unwrap());
    assert!(s.seen(&capture_job_key(done.id)).await.unwrap());
    assert!(s.seen(&capture_job_key(given_up.id)).await.unwrap());
    assert!(!s.seen(&capture_job_key(left.id)).await.unwrap());
    // The listing: oldest first, the two left-behind ones and nothing else.
    let found = s.unprocessed_captures(u32::MAX).await.unwrap();
    assert_eq!(
        found.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![old.id, left.id],
        "oldest first; the queued, done, given-up, imported and filed ones are out: {found:?}"
    );
    // The limit bounds it and keeps the oldest, not just the right number.
    let bounded = s.unprocessed_captures(1).await.unwrap();
    assert_eq!(
        bounded.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![old.id],
        "the limit keeps the oldest one: {bounded:?}"
    );
    // `0` means no limit, like every other port: everything comes back.
    assert_eq!(
        s.unprocessed_captures(0).await.unwrap().len(),
        2,
        "limit 0 means no limit"
    );
}
