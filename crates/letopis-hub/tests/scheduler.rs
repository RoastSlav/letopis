//! The scheduler's pure half: which jobs are due at a given moment.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for library code (same reason as the testkit's crate-level allow)"
)]

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use letopis_config::{Dreaming, Schedule};
use letopis_core::job::JobKind;
use letopis_hub::scheduler::{PluginSchedule, due_jobs, plugin_jobs};
use letopis_testkit::fixtures::ts;

/// The user's time zone, as the config uses it.
fn sofia() -> TimeZone {
    TimeZone::get("Europe/Sofia").unwrap()
}

/// The example config's schedule: morning 08:30, evening review 19:00.
fn schedule() -> Schedule {
    Schedule {
        morning: Time::new(8, 30, 0, 0).unwrap(),
        morning_on_first_message: true,
        evening_review: Time::new(19, 0, 0, 0).unwrap(),
    }
}

/// The user's dreaming config: quiet 01:00–06:00, on, 20 calls, 60 min.
fn dreaming() -> Dreaming {
    Dreaming {
        quiet_start: Time::new(1, 0, 0, 0).unwrap(),
        quiet_end: Time::new(6, 0, 0, 0).unwrap(),
        enabled: true,
        max_model_calls: 20,
        max_minutes: 60,
    }
}

/// The unique keys of a due list, in order.
fn keys(now: Timestamp, tz: &TimeZone, schedule: &Schedule, dreaming: &Dreaming) -> Vec<String> {
    due_jobs(now, tz, schedule, dreaming)
        .into_iter()
        .map(|job| job.unique_key.unwrap_or_default())
        .collect()
}

/// At 08:31 local with the morning at 08:30, `morning:<date>` is due, with
/// `run_at` at today's 08:30 local.
#[test]
fn a_minute_after_morning_the_morning_job_is_due() {
    let tz = sofia();
    let schedule = schedule();
    // December is EET (UTC+2): 08:31 local is 06:31 UTC.
    let now = ts("2026-12-09T06:31:00Z");

    let morning = due_jobs(now, &tz, &schedule, &dreaming())
        .into_iter()
        .find(|job| job.kind == JobKind::morning())
        .expect("the morning job is due one minute after 08:30");
    assert_eq!(morning.unique_key.as_deref(), Some("morning:2026-12-09"));
    assert_eq!(morning.run_at, ts("2026-12-09T06:30:00Z"));
}

/// At 08:29 local the morning job is not due yet.
#[test]
fn two_minutes_before_morning_nothing_is_due() {
    let tz = sofia();
    let schedule = schedule();
    let now = ts("2026-12-09T06:29:00Z");

    let found = keys(now, &tz, &schedule, &dreaming());
    assert!(
        !found.iter().any(|key| key.starts_with("morning:")),
        "morning is not due at 08:29: {found:?}"
    );
}

/// At 15:00 local the 08:30 morning is more than 6 hours late and no longer
/// due; the 19:00 evening has not come. The 01:00 dream is 14 hours past, too.
#[test]
fn six_hours_late_a_job_is_no_longer_due() {
    let tz = sofia();
    let schedule = schedule();
    // 15:00 local is 13:00 UTC: 6.5 h after the morning, 12 h after the dream.
    let now = ts("2026-12-09T13:00:00Z");

    let found = keys(now, &tz, &schedule, &dreaming());
    assert!(
        found.iter().all(|key| key.starts_with("export_vault:")),
        "no daily job is due at 15:00 (only the quarter-hour export): {found:?}"
    );
}

/// The keys are stable across calls — the same moment gives the same jobs, so
/// the scheduler's unique keys keep it idempotent. At 05:00 local the 01:00 dream is
/// within the 6-hour window and due.
#[test]
fn keys_are_stable_across_calls() {
    let tz = sofia();
    let schedule = schedule();
    // 05:00 local is 03:00 UTC: 4 h after the 01:00 dream (23:00 UTC the day before).
    let now = ts("2026-12-09T03:00:00Z");

    let first = due_jobs(now, &tz, &schedule, &dreaming());
    let second = due_jobs(now, &tz, &schedule, &dreaming());
    assert_eq!(first, second, "the same moment gives the same jobs");
    assert!(
        first
            .iter()
            .any(|job| job.unique_key.as_deref() == Some("dream:2026-12-09")),
        "the 01:00 dream is within the 6-hour window at 05:00"
    );
}

/// The scheduler enqueues `dream:<date>` at the quiet start (01:00
/// local) and never the tidy job — tidy is a dream module now, not a schedule entry.
#[test]
fn the_dream_job_is_due_at_quiet_start_and_tidy_never_is() {
    let tz = sofia();
    let schedule = schedule();
    // 05:00 local is 03:00 UTC: 01:00 local on 2026-12-09 is 23:00 UTC on 2026-12-08.
    let now = ts("2026-12-09T03:00:00Z");

    let jobs = due_jobs(now, &tz, &schedule, &dreaming());
    let dream = jobs
        .iter()
        .find(|job| job.kind == JobKind::dream())
        .expect("the dream job is due");
    assert_eq!(dream.unique_key.as_deref(), Some("dream:2026-12-09"));
    assert_eq!(dream.run_at, ts("2026-12-08T23:00:00Z"));
    assert!(
        !jobs.iter().any(|job| job.kind == JobKind::tidy()),
        "the tidy job is never enqueued: {jobs:?}"
    );
}

/// A DST day in Europe/Sofia (2027-03-28, clocks jump 03:00 → 04:00) still
/// gives the right UTC time: the 01:00 dream is EET (UTC+2), so 23:00 UTC the day
/// before, and it is within the window at 05:31 local (02:31 UTC, EEST).
#[test]
fn a_dst_day_still_gives_the_right_utc_time() {
    let tz = sofia();
    let schedule = schedule();
    // 05:31 local on the DST day is 02:31 UTC (EEST, UTC+3).
    let now = ts("2027-03-28T02:31:00Z");

    let morning = due_jobs(now, &tz, &schedule, &dreaming())
        .into_iter()
        .find(|job| job.kind == JobKind::dream())
        .expect("the dream job is due");
    assert_eq!(morning.run_at, ts("2027-03-27T23:00:00Z"));
    assert_eq!(morning.unique_key.as_deref(), Some("dream:2027-03-28"));
}

fn finance() -> Vec<PluginSchedule> {
    vec![PluginSchedule {
        name: "finance".to_string(),
        jobs: vec![("sync".to_string(), 360)],
    }]
}

/// A 6-hour job gives one job per slot: the same slot twice gives the same key, the next
/// slot a new one; `run_at` and the payload's `slot_start` are the slot's start.
#[test]
fn a_plugin_job_is_one_job_per_slot() {
    // 2026-12-09T07:00Z is slot 4 of the day's 6-hour slots, counted from the epoch.
    let early = plugin_jobs(ts("2026-12-09T07:10:00Z"), &finance());
    let late = plugin_jobs(ts("2026-12-09T11:59:00Z"), &finance());
    let next = plugin_jobs(ts("2026-12-09T12:00:00Z"), &finance());
    assert_eq!(early.len(), 1);
    assert_eq!(early[0].kind, JobKind::plugin_job());
    assert_eq!(
        early[0].unique_key, late[0].unique_key,
        "same slot, same key"
    );
    assert_ne!(
        early[0].unique_key, next[0].unique_key,
        "next slot, new key"
    );
    let slot = ts("2026-12-09T07:10:00Z").as_second() / (360 * 60);
    assert_eq!(
        early[0].unique_key.as_deref(),
        Some(format!("plugin:finance:sync:{slot}").as_str())
    );
    assert_eq!(early[0].run_at, ts("2026-12-09T06:00:00Z"));
    assert_eq!(
        early[0].payload,
        serde_json::json!({
            "plugin": "finance",
            "job": "sync",
            "slot_start": "2026-12-09T06:00:00Z",
        })
    );
    assert_eq!(next[0].run_at, ts("2026-12-09T12:00:00Z"));
}

/// No plugins, no plugin jobs; the daily jobs do not depend on the list.
#[test]
fn without_plugins_there_are_no_plugin_jobs() {
    assert!(plugin_jobs(ts("2026-12-09T07:10:00Z"), &[]).is_empty());
    let none = vec![PluginSchedule {
        name: "idle".to_string(),
        jobs: Vec::new(),
    }];
    assert!(plugin_jobs(ts("2026-12-09T07:10:00Z"), &none).is_empty());
}
