//! The real clock: the one place in the code that reads the system time (rule R14).
//! Tests use the testkit's `FakeClock` instead; the simulation (`letopis sim`) uses
//! [`SimClock`], the same port with a time it is told to hold.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::ports::Clock;
use std::sync::Mutex;

/// The system clock in the user's time zone.
pub struct SystemClock {
    tz: TimeZone,
}

impl SystemClock {
    /// A clock in `tz`.
    pub fn new(tz: TimeZone) -> Self {
        Self { tz }
    }
}

impl Clock for SystemClock {
    /// The current time.
    #[allow(clippy::disallowed_methods, reason = "the real clock (R14)")]
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    /// The user's time zone.
    fn time_zone(&self) -> TimeZone {
        self.tz.clone()
    }
}

/// A clock the simulation sets: `now` returns the time it was told to hold, and
/// [`SimClock::set`] / [`SimClock::advance`] move it. The same [`Clock`] port as
/// [`SystemClock`], so the hub, the engine and the scheduler run over it unchanged;
/// the interior mutability lets the sim (and the tests) move time between calls.
pub struct SimClock {
    now: Mutex<Timestamp>,
    tz: TimeZone,
}

impl SimClock {
    /// A clock in `tz`, starting at the real current time; the script's first step
    /// sets it wherever it wants.
    #[allow(
        clippy::disallowed_methods,
        reason = "the sim's clock starts at the real time (R14: this is the hub, the adapter side)"
    )]
    pub fn new(tz: TimeZone) -> Self {
        Self::at(tz, Timestamp::now())
    }

    /// A clock in `tz`, starting at `now`.
    pub fn at(tz: TimeZone, now: Timestamp) -> Self {
        Self {
            now: Mutex::new(now),
            tz,
        }
    }

    /// Jumps to `to`.
    pub fn set(&self, to: Timestamp) {
        if let Ok(mut now) = self.now.lock() {
            *now = to;
        }
    }

    /// Moves time forward by `by` (a negative duration moves it back).
    pub fn advance(&self, by: jiff::SignedDuration) {
        if let Ok(mut now) = self.now.lock() {
            *now = now.checked_add(by).unwrap_or(*now);
        }
    }
}

impl Clock for SimClock {
    /// The time the sim set.
    fn now(&self) -> Timestamp {
        self.now.lock().map(|n| *n).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    /// The user's time zone.
    fn time_zone(&self) -> TimeZone {
        self.tz.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_testkit::fixtures;

    /// Smoke test: `now()` and `today()` give a sane date in the user's zone.
    #[test]
    fn today_is_a_date() {
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let clock = SystemClock::new(tz);
        let today = clock.today();
        assert!(today.year() >= 2024, "year {}", today.year());
        assert!((1..=12).contains(&today.month()), "month {}", today.month());
        assert!((1..=31).contains(&today.day()), "day {}", today.day());
        // The clock is not before the epoch and the zone is the one we gave it.
        assert!(clock.now().as_second() > 1_700_000_000);
        assert_eq!(clock.time_zone().iana_name(), Some("Europe/Sofia"));
    }

    /// The sim clock reports the time it was set to, and moving it moves `now()`.
    #[test]
    fn the_sim_clock_reports_the_time_it_was_set_to() {
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let clock = SimClock::at(tz.clone(), fixtures::ts("2026-12-13T06:05:00Z"));
        assert_eq!(clock.now(), fixtures::ts("2026-12-13T06:05:00Z"));
        assert_eq!(clock.time_zone().iana_name(), Some("Europe/Sofia"));
        clock.set(fixtures::ts("2026-12-14T18:00:00Z"));
        assert_eq!(clock.now(), fixtures::ts("2026-12-14T18:00:00Z"));
        clock.advance(jiff::SignedDuration::from_mins(15));
        assert_eq!(clock.now(), fixtures::ts("2026-12-14T18:15:00Z"));
        // `today` follows the set time through the zone.
        assert_eq!(
            clock.today(),
            fixtures::ts("2026-12-14T18:15:00Z")
                .to_zoned_datetime(tz)
                .date()
        );
    }
}
