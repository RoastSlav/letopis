//! Outage wait back-off: when a model is down with no known retry time.

use jiff::{SignedDuration, Timestamp};

/// First outage wait when no retry time is known.
pub const OUTAGE_WAIT: SignedDuration = SignedDuration::from_mins(5);

/// Longest a single unknown-outage wait grows to: backs off, doesn't poll.
pub const OUTAGE_WAIT_MAX: SignedDuration = SignedDuration::from_hours(1);

/// The longest a capture may wait for an outage before it is given up on.
pub const OUTAGE_WAIT_CAP: SignedDuration = SignedDuration::from_hours(24);

/// The back-off for an unknown outage, by which wait this is for the job:
/// 5, 10, 20, 40, capped at 60 minutes. The first wait is `1`.
#[must_use]
pub fn outage_backoff(wait_number: u32) -> SignedDuration {
    let mins = match wait_number {
        0 | 1 => 5,
        2 => 10,
        3 => 20,
        4 => 40,
        _ => 60,
    };
    SignedDuration::from_mins(mins)
}

/// When a job should come back after a model outage: the provider's own
/// `retry_at` when known, otherwise a growing back-off by the number of waits
/// this job has already made.
#[must_use]
pub fn outage_wait_until(
    now: Timestamp,
    retry_at: Option<Timestamp>,
    wait_number: u32,
) -> Timestamp {
    if let Some(retry_at) = retry_at {
        return retry_at;
    }
    now.checked_add(outage_backoff(wait_number)).unwrap_or(now)
}

/// Whether waiting for an outage has gone on longer than the cap: `start` is
/// when this job first waited (`saved_at` for the process job, the first wait
/// time for the check job).
#[must_use]
pub fn outage_wait_expired(start: Timestamp, now: Timestamp) -> bool {
    start
        .checked_add(OUTAGE_WAIT_CAP)
        .is_ok_and(|deadline| now >= deadline)
}

#[cfg(test)]
mod outage_tests {
    use super::{outage_backoff, outage_wait_expired, outage_wait_until};
    use jiff::{SignedDuration, Timestamp};

    #[test]
    fn unknown_outage_backoff_grows_and_caps() {
        // 5, 10, 20, 40, then capped at 60, by wait number.
        assert_eq!(outage_backoff(1), SignedDuration::from_mins(5));
        assert_eq!(outage_backoff(2), SignedDuration::from_mins(10));
        assert_eq!(outage_backoff(3), SignedDuration::from_mins(20));
        assert_eq!(outage_backoff(4), SignedDuration::from_mins(40));
        assert_eq!(outage_backoff(5), SignedDuration::from_mins(60));
        assert_eq!(outage_backoff(10), SignedDuration::from_mins(60));
    }

    #[test]
    fn first_wait_of_a_capture_saved_hours_ago_is_five_minutes() {
        // Saved 3 hours ago, but this is the first wait: 5 minutes, not an hour.
        let now: Timestamp = "2026-05-13T13:00:00Z".parse().unwrap();
        let saved: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let _ = saved;
        assert_eq!(
            outage_wait_until(now, None, 1),
            "2026-05-13T13:05:00Z".parse().unwrap()
        );
    }

    #[test]
    fn known_retry_at_wins_and_cap_uses_the_start_time() {
        let now: Timestamp = "2026-05-13T10:00:00Z".parse().unwrap();
        let retry_at: Timestamp = "2026-05-13T10:03:00Z".parse().unwrap();
        assert_eq!(outage_wait_until(now, Some(retry_at), 1), retry_at);
        let start: Timestamp = "2026-05-12T09:59:59Z".parse().unwrap();
        assert!(outage_wait_expired(start, now));
        let fresh: Timestamp = "2026-05-13T09:00:00Z".parse().unwrap();
        assert!(!outage_wait_expired(fresh, now));
    }
}
