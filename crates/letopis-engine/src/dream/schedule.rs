//! The dream night's schedule: the run's deadline, the morning time of the proposal
//! cards and the day the cards go out. These live here — an `impl Dream` in a child
//! module — to keep `mod.rs` under the 500-line limit (R7).

use super::Dream;
use super::PROPOSALS_ATTEMPTS;
use jiff::Timestamp;
use jiff::{SignedDuration, civil::Date};
use letopis_core::job::{JobKind, NewJob};

impl Dream {
    /// Queues the `proposals` job: the open proposal cards go out once the night
    /// completes. The key is the cards day ([`Self::cards_day`]), so a re-run of the
    /// same night queues once; a night that did not complete queues nothing — its
    /// retry does. A store that cannot take the job is logged, not fatal: the night
    /// is already done, and `/proposals` reaches the user meanwhile.
    ///
    /// No cards at night — the job runs at the morning-message time on the cards
    /// day when that lies ahead, and right away when it has passed
    /// (or is not configured).
    pub(super) async fn enqueue_proposals(&self, date: Date, now: Timestamp) {
        let day = self.cards_day(date);
        let key = format!("proposals:{day}");
        let run_at = self.morning_run_at(day, now);
        match self
            .deps
            .store
            .enqueue(NewJob {
                kind: JobKind::proposals(),
                payload: serde_json::json!({}),
                run_at,
                unique_key: Some(key),
                max_attempts: PROPOSALS_ATTEMPTS,
            })
            .await
        {
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "could not enqueue the proposals job"),
        }
    }

    /// The cards day: the day the proposal cards go out. When the quiet window
    /// crosses midnight (`quiet_end <= quiet_start`) and the morning time is earlier
    /// than `quiet_start`, it is `date + 1` — the morning belongs to the night's next
    /// day; else `date`. With no morning time it is `date`.
    fn cards_day(&self, date: Date) -> Date {
        let crosses_midnight = self.settings.quiet_end <= self.settings.quiet_start;
        let morning_before_start = self
            .deps
            .morning_at
            .is_some_and(|at| at < self.settings.quiet_start);
        if crosses_midnight && morning_before_start {
            date.checked_add(SignedDuration::from_hours(24))
                .unwrap_or(date)
        } else {
            date
        }
    }

    /// When the proposals job runs: the morning-message time on the
    /// cards day when it lies ahead of `now`; `now` itself when it has passed,
    /// cannot be expressed on that date (a DST gap), or is not configured.
    pub(super) fn morning_run_at(&self, date: Date, now: Timestamp) -> Timestamp {
        let Some(at) = self.deps.morning_at else {
            return now;
        };
        match self
            .deps
            .clock
            .time_zone()
            .to_timestamp(at.to_datetime(date))
        {
            Ok(run_at) if run_at > now => run_at,
            _ => now,
        }
    }

    /// The run's deadline: the earlier of the start plus `max_minutes` and the window
    /// end — `quiet_start` on the job's date `date` to `quiet_end` on that date, plus
    /// one day when the window crosses midnight. A quiet end
    /// that does not exist on a DST day leaves the minutes limit.
    pub(super) fn deadline(&self, date: Date, now: Timestamp) -> Timestamp {
        let minutes = i64::try_from(self.settings.max_minutes).unwrap_or(i64::MAX);
        let limit = now
            .checked_add(SignedDuration::from_mins(minutes))
            .unwrap_or(now);
        // The window ends on the job's date, or the next day when it crosses midnight.
        let end_date = if self.settings.quiet_end <= self.settings.quiet_start {
            date.checked_add(SignedDuration::from_hours(24))
                .unwrap_or(date)
        } else {
            date
        };
        match self
            .deps
            .clock
            .time_zone()
            .to_timestamp(self.settings.quiet_end.to_datetime(end_date))
        {
            Ok(quiet_end) => limit.min(quiet_end),
            Err(e) => {
                tracing::warn!(error = %e, "the quiet end cannot be expressed on the end date; the minutes limit holds");
                limit
            }
        }
    }
}
