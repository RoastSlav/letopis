//! A clock that only moves when told to.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use letopis_core::ports::Clock;
use std::sync::Mutex;

/// A fake [`Clock`]: starts at a fixed time in `Europe/Sofia` and moves only with
/// [`FakeClock::advance`] or [`FakeClock::set`].
#[derive(Debug)]
pub struct FakeClock {
    now: Mutex<Timestamp>,
    tz: TimeZone,
}

impl FakeClock {
    /// Starts at 2026-12-08 10:00 UTC (12:00 in Sofia).
    pub fn new() -> Self {
        Self::at(crate::fixtures::ts("2026-12-08T10:00:00Z"))
    }

    /// Starts at the given time.
    pub fn at(now: Timestamp) -> Self {
        let tz = TimeZone::get("Europe/Sofia").unwrap_or(TimeZone::UTC);
        Self {
            now: Mutex::new(now),
            tz,
        }
    }

    /// Moves time forward.
    pub fn advance(&self, by: SignedDuration) {
        if let Ok(mut now) = self.now.lock() {
            *now = now.checked_add(by).unwrap_or(*now);
        }
    }

    /// Jumps to a time.
    pub fn set(&self, to: Timestamp) {
        if let Ok(mut now) = self.now.lock() {
            *now = to;
        }
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        self.now.lock().map(|n| *n).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    fn time_zone(&self) -> TimeZone {
        self.tz.clone()
    }
}
