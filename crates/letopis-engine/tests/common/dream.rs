//! Dream-module fixtures shared by the engine's dream tests: the quiet window, the
//! settings and deadlines they run under.

use super::Testbed;
use jiff::Timestamp;
use letopis_core::ports::KvStore;
use letopis_engine::dream::{DreamSettings, LAST_RUN_KEY};
use letopis_testkit::fixtures::ts;
use serde_json::json;

/// The clock sits inside the quiet window: 2026-12-08 23:30 UTC is 2026-12-09 01:30 in
/// Sofia (winter, UTC+2), an hour after the 01:00 quiet start.
pub const INSIDE_WINDOW: &str = "2026-12-08T23:30:00Z";

/// An hour before [`INSIDE_WINDOW`]: the last completed dream run for the dream tests.
pub const AN_HOUR_AGO: &str = "2026-12-08T22:30:00Z";

/// The user's dreaming settings, with the window the clock sits in.
pub fn dream_settings() -> DreamSettings {
    DreamSettings {
        quiet_start: jiff::civil::Time::new(1, 0, 0, 0).unwrap(),
        quiet_end: jiff::civil::Time::new(6, 0, 0, 0).unwrap(),
        enabled: true,
        max_model_calls: 20,
        max_minutes: 60,
    }
}

/// A deadline far enough that the window check never fires in a service-level test.
pub fn far_future() -> Timestamp {
    ts("2027-01-01T00:00:00Z")
}

/// Sets the clock inside the quiet window and records a last completed dream run an
/// hour ago, so the wake gate has a watermark to look past.
pub async fn set_quiet_night(tb: &Testbed) {
    tb.clock.set(ts(INSIDE_WINDOW));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!(AN_HOUR_AGO))
        .await
        .unwrap();
}

/// A testbed inside the quiet window with a last completed dream run an hour ago, so
/// the wake gate has a watermark to look past.
pub async fn night() -> Testbed {
    let tb = Testbed::new();
    set_quiet_night(&tb).await;
    tb
}
