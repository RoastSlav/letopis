//! Contract: the `/status` counts — `count_captures_since` and
//! `count_unprocessed_captures`, the counts that replaced the row reads. Each test's
//! expected value comes only from the rows it saved: nothing else in the store can
//! give it another way.

use super::FullStore;
use crate::fixtures::{text_capture, ts};

/// `count_captures_since` counts by `said_at`, inclusive: a capture said exactly at
/// `since` counts, one said before it does not, and the count equals the length of
/// `recent_captures` over the same window.
pub async fn count_captures_since_counts_by_said_at_inclusive(s: &impl FullStore) {
    for (i, t) in [
        "2026-12-01T10:00:00Z",
        "2026-12-07T10:00:00Z",
        "2026-12-08T10:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        s.save_capture(text_capture(&format!("m{i}"), ts(t)), ts(t))
            .await
            .unwrap();
    }
    // m1 is said exactly at `since`: inclusive, it counts with m2.
    let since = ts("2026-12-07T10:00:00Z");
    assert_eq!(s.count_captures_since(since).await.unwrap(), 2);
    assert_eq!(
        s.count_captures_since(since).await.unwrap(),
        s.recent_captures(since, 10).await.unwrap().len() as u32,
        "the count equals the list it replaced"
    );
    // Nothing said at or after the latest: zero.
    assert_eq!(
        s.count_captures_since(ts("2026-12-09T00:00:00Z"))
            .await
            .unwrap(),
        0,
        "nothing said after the window"
    );
}

/// `count_unprocessed_captures` equals the length of `unprocessed_captures(0)` for a
/// mixed set, and the mixed set can only give it through the two left-behind
/// captures: imported, filed and job-bearing ones are out.
pub async fn count_unprocessed_captures_matches_the_unprocessed_list(s: &impl FullStore) {
    use letopis_core::capture::{CaptureSource, CaptureStatus, capture_job_key};
    use letopis_core::ports::CaptureJob;

    // Counted: pending, not imported, no job ever — two of them.
    s.save_capture(
        text_capture("left behind", ts("2026-12-08T09:00:00Z")),
        ts("2026-12-08T09:00:01Z"),
    )
    .await
    .unwrap();
    s.save_capture(
        text_capture("another one", ts("2026-12-08T09:00:00Z")),
        ts("2026-12-08T09:00:01Z"),
    )
    .await
    .unwrap();
    // Not counted: imported — the importer files its own way, no job by design.
    let mut imported = text_capture("imported", ts("2026-12-08T09:00:00Z"));
    imported.source = CaptureSource::Import;
    s.save_capture(imported, ts("2026-12-08T09:00:01Z"))
        .await
        .unwrap();
    // Not counted: `Filed` — the status alone excludes it.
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
    // Not counted: its job is queued — a job ever seen with its key is out.
    let queued = s
        .save_capture_queued(
            text_capture("has a queued job", ts("2026-12-08T09:00:00Z")),
            ts("2026-12-08T09:00:01Z"),
            CaptureJob {
                source: None,
                source_turns: None,
                run_at: ts("2026-12-08T09:05:00Z"),
                max_attempts: 3,
            },
        )
        .await
        .unwrap();
    assert!(s.seen(&capture_job_key(queued.id)).await.unwrap());
    assert_eq!(
        s.count_unprocessed_captures().await.unwrap(),
        s.unprocessed_captures(0).await.unwrap().len() as u32,
        "the count equals the list"
    );
    assert_eq!(
        s.count_unprocessed_captures().await.unwrap(),
        2,
        "the two left-behind ones only"
    );
}
