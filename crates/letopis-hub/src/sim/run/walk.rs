//! The `until` step's clock walk: instead of stepping through every quarter hour,
//! the clock jumps to the next stop — the earliest of the `until` time, the next
//! scheduled time ([`next_due_after`](crate::scheduler::next_due_after)) and the
//! earliest queued run (`earliest_run_at`, retries included). `--quarter-steps`
//! keeps the old quarter-hour walk for comparison.

use jiff::Timestamp;

/// The quarter hour the old walk stepped through, in seconds.
pub const QUARTER_SECS: i64 = 15 * 60;

/// The next stop after `now`: the earliest of `until` and the candidates (scheduled
/// times, queued run times) that lie after `now`; candidates at or before `now` are
/// ignored — everything due has already drained. A stop is always after `now`
/// (`until` is, and the candidates that pass the filter are), so the walk makes
/// progress.
#[must_use]
pub fn next_stop(now: Timestamp, until: Timestamp, candidates: &[Timestamp]) -> Timestamp {
    let mut target = until;
    for candidate in candidates {
        if *candidate > now && *candidate < target {
            target = *candidate;
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_testkit::fixtures;

    /// No candidates: the stop is `until` — the walk jumps straight to the end.
    #[test]
    fn no_candidates_stop_at_until() {
        let now = fixtures::ts("2026-12-13T06:00:00Z");
        let until = fixtures::ts("2026-12-14T06:00:00Z");
        assert_eq!(next_stop(now, until, &[]), until);
    }

    /// A candidate at or before `now` is ignored: everything due has drained, so the
    /// stop is the next candidate after `now`, else `until`.
    #[test]
    fn past_candidates_are_ignored() {
        let now = fixtures::ts("2026-12-13T06:00:00Z");
        let until = fixtures::ts("2026-12-14T06:00:00Z");
        let past = fixtures::ts("2026-12-13T05:00:00Z");
        let same = now;
        assert_eq!(next_stop(now, until, &[past, same]), until);
        let future = fixtures::ts("2026-12-13T18:00:00Z");
        assert_eq!(next_stop(now, until, &[past, same, future]), future);
    }

    /// The earliest candidate wins, and one past `until` does not hold the walk back.
    #[test]
    fn the_earliest_candidate_wins() {
        let now = fixtures::ts("2026-12-13T06:00:00Z");
        let until = fixtures::ts("2026-12-14T06:00:00Z");
        let late = fixtures::ts("2026-12-13T20:00:00Z");
        let early = fixtures::ts("2026-12-13T08:30:00Z");
        let retry = fixtures::ts("2026-12-13T08:30:30Z");
        assert_eq!(
            next_stop(now, until, &[late, retry, early]),
            early,
            "the scheduled time comes before the retry"
        );
        let after_until = fixtures::ts("2026-12-15T06:00:00Z");
        assert_eq!(
            next_stop(now, until, &[after_until]),
            until,
            "a candidate past `until` does not hold the walk back"
        );
    }
}
