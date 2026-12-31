//! The dreaming settings, plain data the hub copies from `[dreaming]`.

use jiff::civil::Time;

/// The dreaming settings for one run: the quiet window and its per-run limits. The
/// engine cannot depend on `letopis-config` (ARCHITECTURE.md §2), so the hub copies the
/// values here — like [`Deps::morning_on_first_message`](crate::deps::Deps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DreamSettings {
    /// The quiet window begins, local time (01:00). The scheduler
    /// enqueues the dream job at this time.
    pub quiet_start: Time,
    /// The quiet window ends, local time (06:00); no module starts
    /// after it.
    pub quiet_end: Time,
    /// Whether the dream job runs at all (`[dreaming] enabled`).
    pub enabled: bool,
    /// Model calls per run; a module that uses them all stops cleanly.
    pub max_model_calls: u32,
    /// Minutes per run; the deadline is the earlier of the run's start plus this and
    /// the quiet end (tomorrow's, when the window crosses midnight). It is checked
    /// between modules, so a module that already started runs to its end.
    pub max_minutes: u64,
}

impl Default for DreamSettings {
    /// The defaults: quiet 01:00–06:00, on, 20 calls,
    /// 60 minutes. `Time::new` only fails on out-of-range components; these are in range,
    /// so the fallback to midnight never actually fires.
    fn default() -> Self {
        Self {
            quiet_start: Time::new(1, 0, 0, 0).unwrap_or(Time::MIN),
            quiet_end: Time::new(6, 0, 0, 0).unwrap_or(Time::MIN),
            enabled: true,
            max_model_calls: 20,
            max_minutes: 60,
        }
    }
}
