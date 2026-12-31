//! The scheduler: enqueues the recurring daily jobs (the dream run, the morning message,
//! the evening review, the daily price refresh) and the quarter-hourly vault export,
//! with unique keys, so a restart never doubles them.

use std::future::Future;
use std::time::Duration;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp};
use letopis_config::{Dreaming, Schedule};
use letopis_core::job::{JobKind, NewJob};
use letopis_engine::deps::Deps;
use letopis_engine::error::EngineError;

use crate::plugins::PluginRegistry;

/// How often the scheduler checks what is due.
const TICK: Duration = Duration::from_secs(60);
/// A job is due from its time until 6 hours later: a late start still runs today's
/// job once, and a job older than that belongs to yesterday. The window is the
/// engine's ([`MORNING_DUE_WINDOW`](letopis_engine::proposals::MORNING_DUE_WINDOW)) —
/// the proposals job that waits for the morning message uses
/// the same one, so the two cannot drift apart.
const DUE_WINDOW: SignedDuration = letopis_engine::proposals::MORNING_DUE_WINDOW;
/// Seconds in a quarter hour: the vault export's cadence.
const QUARTER_SECS: i64 = 15 * 60;
/// How many attempts a scheduled job gets before the queue gives up.
const MAX_ATTEMPTS: u32 = 3;

/// The jobs due at `now` in the user's time zone: today's dream run (at the quiet
/// start), morning message, evening review and the daily price-list refresh
/// — each with the unique key `<kind>:<YYYY-MM-DD>` — plus the vault export of the
/// current quarter hour. Only jobs whose time has passed but is less than 6 hours ago
/// are returned, so a late start still runs today's job once. Pure: the scheduler loop
/// and the tests both use it.
#[must_use]
pub fn due_jobs(
    now: Timestamp,
    tz: &TimeZone,
    schedule: &Schedule,
    dreaming: &Dreaming,
) -> Vec<NewJob> {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let mut jobs: Vec<NewJob> = Vec::new();
    for (kind, at) in [
        (JobKind::dream(), dreaming.quiet_start),
        (JobKind::morning(), schedule.morning),
        (JobKind::evening_review(), schedule.evening_review),
        (JobKind::pricing_refresh(), pricing_refresh_at()),
    ] {
        // The configured local time may not exist on a DST day (a spring-forward gap);
        // jiff resolves a gap to the time after it and a fold to its first pass. A
        // time outside every representable range is skipped, not guessed.
        let Ok(run_at) = tz.to_timestamp(at.to_datetime(today)) else {
            tracing::warn!(kind = %kind, "a scheduled time cannot be expressed today");
            continue;
        };
        if run_at <= now && now - run_at < DUE_WINDOW {
            jobs.push(daily(kind, today, run_at));
        }
    }
    jobs.push(export_vault(now, tz));
    jobs
}

/// One daily job: run at `run_at`, unique key `<kind>:<YYYY-MM-DD>`.
pub(crate) fn daily(kind: JobKind, today: Date, run_at: Timestamp) -> NewJob {
    let unique_key = format!("{}:{today}", kind.as_str());
    NewJob {
        kind,
        payload: serde_json::json!({}),
        run_at,
        unique_key: Some(unique_key),
        max_attempts: MAX_ATTEMPTS,
    }
}

/// A plugin that may run its jobs: its name and each manifest job with its interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSchedule {
    /// The plugin's name.
    pub name: String,
    /// `(job, every_minutes)` for each job the manifest declares.
    pub jobs: Vec<(String, u32)>,
}

/// One [`JobKind::plugin_job`] per plugin job for the interval slot `now` is in: the slot is
/// `floor(unix_seconds / (every_minutes * 60))`, so a job is due at most once per interval and
/// a late start runs the current slot once. `run_at` and the payload's `slot_start` are the
/// slot's start; the unique key is `plugin:<name>:<job>:<slot>`. Pure; `due_jobs` is untouched.
#[must_use]
pub fn plugin_jobs(now: Timestamp, plugins: &[PluginSchedule]) -> Vec<NewJob> {
    let seconds = now.as_second();
    let mut jobs = Vec::new();
    for plugin in plugins {
        for (job, every_minutes) in &plugin.jobs {
            let length = i64::from(*every_minutes) * 60;
            if length <= 0 {
                continue;
            }
            let slot = seconds.div_euclid(length);
            let Ok(slot_start) = Timestamp::from_second(slot * length) else {
                continue;
            };
            jobs.push(NewJob {
                kind: JobKind::plugin_job(),
                payload: serde_json::json!({
                    "plugin": plugin.name,
                    "job": job,
                    "slot_start": slot_start,
                }),
                run_at: slot_start,
                unique_key: Some(format!("plugin:{}:{job}:{slot}", plugin.name)),
                max_attempts: MAX_ATTEMPTS,
            });
        }
    }
    jobs
}

/// The next time after `now` when a new daily job becomes due: for each scheduled
/// time (the quiet start, the morning message, the evening review and the price
/// refresh), the first occurrence strictly after `now` — today's when it has not
/// passed, tomorrow's when it has — and the earliest of those. The vault export's
/// quarter hour is no candidate: a run that wants the exports (`--export-vault`)
/// walks quarter hours, and the jump is for runs without them. Pure: the sim's
/// `until` step reads it, the production loop keeps its quarter-hour tick.
#[must_use]
pub fn next_due_after(
    now: Timestamp,
    tz: &TimeZone,
    schedule: &Schedule,
    dreaming: &Dreaming,
) -> Option<Timestamp> {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let tomorrow = today.checked_add(Span::new().days(1)).ok()?;
    let mut next: Option<Timestamp> = None;
    for at in [
        dreaming.quiet_start,
        schedule.morning,
        schedule.evening_review,
        pricing_refresh_at(),
    ] {
        for day in [today, tomorrow] {
            // The configured local time may not exist on a DST day (a spring-forward
            // gap); jiff resolves a gap to the time after it and a fold to its first
            // pass. A time that cannot be expressed on either day is skipped, not
            // guessed — the same rule as [`due_jobs`].
            let Ok(run_at) = tz.to_timestamp(at.to_datetime(day)) else {
                continue;
            };
            if run_at > now && next.is_none_or(|current| run_at < current) {
                next = Some(run_at);
                break;
            }
        }
    }
    next
}

/// The local time the daily price-list refresh runs: 04:00, on the main
/// worker, independent of the dream run. The opt-out (`[pricing] litellm = false`)
/// is checked by the handler, which completes without fetching; the job itself is
/// enqueued either way, so the schedule stays a single pure function.
fn pricing_refresh_at() -> Time {
    // 04:00 is always a valid time; the fallback keeps the no-unwrap rule.
    Time::new(4, 0, 0, 0).unwrap_or(Time::MIN)
}

/// The vault export: every quarter hour, keyed by that quarter hour, so each one is
/// enqueued at most once. Quarters align in UTC, which for every current time zone is
/// the same as aligning them locally.
fn export_vault(now: Timestamp, tz: &TimeZone) -> NewJob {
    let seconds = now.as_second();
    let floored = seconds - seconds.rem_euclid(QUARTER_SECS);
    let run_at = Timestamp::from_second(floored).unwrap_or(now);
    let when = run_at
        .to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%d:%H:%M");
    NewJob {
        kind: JobKind::export_vault(),
        payload: serde_json::json!({}),
        run_at,
        unique_key: Some(format!("export_vault:{when}")),
        max_attempts: MAX_ATTEMPTS,
    }
}

/// Enqueues [`due_jobs`] every 60 s until `shutdown` resolves. Unique keys make it
/// idempotent: a job already queued is not enqueued twice, and a job whose key the
/// queue has seen in any state has already run.
///
/// # Errors
///
/// Store errors are logged and the loop goes on; the result is `Ok` only on shutdown.
pub async fn run(
    deps: Deps,
    schedule: &Schedule,
    dreaming: &Dreaming,
    plugins: &PluginRegistry,
    shutdown: impl Future<Output = ()>,
) -> Result<(), EngineError> {
    tokio::pin!(shutdown);
    loop {
        tick(
            &deps,
            deps.clock.now(),
            &deps.clock.time_zone(),
            schedule,
            dreaming,
            &plugins.schedules(),
        )
        .await;
        tokio::select! {
            () = shutdown.as_mut() => return Ok(()),
            () = tokio::time::sleep(TICK) => {}
        }
    }
}

/// One scheduler pass: enqueues the due jobs whose unique key the queue has not seen.
///
/// The queue's partial unique index only blocks keys of jobs that are not finished,
/// and [`due_jobs`] keeps returning a daily job for 6 hours — without the seen check a
/// completed job would be enqueued again on the next tick and run again.
/// A `seen` failure is logged and the job skipped: a repeat is worse than a retry on
/// the next tick. The simulation's `until` step walks the clock through this same
/// pass, so the nights queue exactly what the live hub would.
pub(crate) async fn tick(
    deps: &Deps,
    now: Timestamp,
    tz: &TimeZone,
    schedule: &Schedule,
    dreaming: &Dreaming,
    plugins: &[PluginSchedule],
) {
    let due = due_jobs(now, tz, schedule, dreaming)
        .into_iter()
        .chain(plugin_jobs(now, plugins));
    for job in due {
        let kind = job.kind.clone();
        let seen = match job.unique_key.as_deref() {
            Some(key) => deps.store.seen(key).await.unwrap_or_else(|e| {
                tracing::error!(error = %e, key, "could not check the job queue; skipping");
                true
            }),
            // due_jobs always sets a key; this is only defensive.
            None => false,
        };
        if seen {
            tracing::debug!(kind = %kind, "scheduled job already seen; not enqueued again");
            continue;
        }
        match deps.store.enqueue(job).await {
            Ok(Some(_)) => tracing::debug!(kind = %kind, "scheduled job enqueued"),
            Ok(None) => {} // already queued: the unique key did its job.
            Err(e) => tracing::error!(error = %e, "could not enqueue a scheduled job"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::Time;
    use letopis_core::ports::JobQueue;
    use letopis_testkit::{FakeClock, MemoryStore, fixtures};
    use std::sync::Arc;

    use crate::testutil::deps;

    /// The example config's schedule: morning 08:30, evening review 19:00.
    fn schedule() -> Schedule {
        Schedule {
            morning: Time::new(8, 30, 0, 0).unwrap(),
            morning_on_first_message: true,
            evening_review: Time::new(19, 0, 0, 0).unwrap(),
        }
    }

    /// The user's dreaming config: quiet 01:00–06:00, on, 20 calls, 60
    /// minutes.
    fn dreaming() -> Dreaming {
        Dreaming {
            quiet_start: Time::new(1, 0, 0, 0).unwrap(),
            quiet_end: Time::new(6, 0, 0, 0).unwrap(),
            enabled: true,
            max_model_calls: 20,
            max_minutes: 60,
        }
    }

    /// With a completed `dream:<date>`, a tick inside the 6-hour window
    /// enqueues nothing for the dream run — and still enqueues the morning job, which
    /// has not run. Without the seen check the dream would run again on every tick.
    #[tokio::test]
    async fn a_completed_daily_job_is_not_enqueued_again() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FakeClock::at(fixtures::ts("2026-12-09T06:31:00Z")));
        let deps = deps(store.clone(), clock, "the tick");
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let schedule = schedule();
        // A quiet start inside the 6-hour window at 06:31 UTC: 03:00 local is 01:00 UTC
        // in winter (the default 01:00 would be 7.5 hours ago then).
        let dreaming = Dreaming {
            quiet_start: Time::new(3, 0, 0, 0).unwrap(),
            ..dreaming()
        };
        // Today's dream, run and done (03:00 local is 01:00 UTC in winter).
        let id = store
            .enqueue(NewJob {
                kind: JobKind::dream(),
                payload: serde_json::json!({}),
                run_at: fixtures::ts("2026-12-09T01:00:00Z"),
                unique_key: Some("dream:2026-12-09".to_string()),
                max_attempts: 3,
            })
            .await
            .unwrap()
            .expect("enqueued");
        store
            .complete(id, fixtures::ts("2026-12-09T01:00:05Z"))
            .await
            .unwrap();

        let now = fixtures::ts("2026-12-09T06:31:00Z");
        tick(&deps, now, &tz, &schedule, &dreaming, &[]).await;

        let lease = SignedDuration::from_mins(5);
        assert!(
            store
                .claim(&[JobKind::dream()], now, lease)
                .await
                .unwrap()
                .is_none(),
            "the completed dream run is not enqueued again"
        );
        assert!(
            store
                .claim(&[JobKind::morning()], now, lease)
                .await
                .unwrap()
                .is_some(),
            "the morning job, which has not run, is enqueued"
        );
    }

    /// The tick queues a plugin job once per slot: a second tick in the slot adds nothing,
    /// even after the first run finished, and the daily jobs still come with it.
    #[tokio::test]
    async fn the_tick_queues_a_plugin_job_once_per_slot() {
        let store = Arc::new(MemoryStore::new());
        let now = fixtures::ts("2026-12-09T07:10:00Z");
        let deps = deps(store.clone(), Arc::new(FakeClock::at(now)), "the tick");
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let plugins = vec![PluginSchedule {
            name: "finance".to_string(),
            jobs: vec![("sync".to_string(), 360)],
        }];
        let lease = SignedDuration::from_mins(5);
        tick(&deps, now, &tz, &schedule(), &dreaming(), &plugins).await;
        let job = store
            .claim(&[JobKind::plugin_job()], now, lease)
            .await
            .unwrap()
            .expect("the plugin job is queued");
        store.complete(job.id, now).await.unwrap();
        let later = fixtures::ts("2026-12-09T08:00:00Z");
        tick(&deps, later, &tz, &schedule(), &dreaming(), &plugins).await;
        assert!(
            store
                .claim(&[JobKind::plugin_job()], later, lease)
                .await
                .unwrap()
                .is_none(),
            "the finished slot is not queued again"
        );
    }

    /// `next_due_after` walks a day: the next quiet start, the price refresh, the
    /// morning message, the evening review and — past all of them — tomorrow's quiet
    /// start, each in winter Sofia (UTC+2).
    #[test]
    fn next_due_after_walks_a_day() {
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let schedule = schedule();
        let dreaming = dreaming();
        // 00:30 local: the quiet start (01:00) is the next.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-12-12T22:30:00Z"),
                &tz,
                &schedule,
                &dreaming
            ),
            Some(fixtures::ts("2026-12-12T23:00:00Z"))
        );
        // 02:00 local: the price refresh (04:00) is the next.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-12-13T00:00:00Z"),
                &tz,
                &schedule,
                &dreaming
            ),
            Some(fixtures::ts("2026-12-13T02:00:00Z"))
        );
        // 05:00 local: the morning message (08:30) is the next.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-12-13T03:00:00Z"),
                &tz,
                &schedule,
                &dreaming
            ),
            Some(fixtures::ts("2026-12-13T06:30:00Z"))
        );
        // 12:00 local: the evening review (19:00) is the next.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-12-13T10:00:00Z"),
                &tz,
                &schedule,
                &dreaming
            ),
            Some(fixtures::ts("2026-12-13T17:00:00Z"))
        );
        // 20:00 local: everything today has passed; tomorrow's quiet start is next.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-12-13T18:00:00Z"),
                &tz,
                &schedule,
                &dreaming
            ),
            Some(fixtures::ts("2026-12-13T23:00:00Z"))
        );
    }

    /// `next_due_after` crosses the DST days of Europe/Sofia, and proves what jiff
    /// does with the gap and the fold: a 03:30 quiet start on the spring-forward
    /// day (2026-03-29) is not skipped — jiff moves it to 04:30 local (01:30 UTC)
    /// — and on the fall-back day (2026-10-25) the fold resolves to its first
    /// pass. After the fold the offsets follow the day: the eve's quiet start is
    /// 22:00 UTC in summer time, the morning message 06:30 UTC in winter time.
    #[test]
    fn next_due_after_crosses_a_dst_day() {
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let schedule = schedule();
        let gap_dreaming = Dreaming {
            quiet_start: Time::new(3, 30, 0, 0).unwrap(),
            ..dreaming()
        };
        // 01:00 UTC on the spring-forward day is 04:00 local, the first instant
        // after the jump: the 03:30 quiet start is moved to 04:30 local (01:30
        // UTC) — the next stop, ahead of the 08:30 morning message (05:30 UTC).
        // A gap time that were skipped instead would answer 05:30 UTC.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-03-29T01:00:00Z"),
                &tz,
                &schedule,
                &gap_dreaming
            ),
            Some(fixtures::ts("2026-03-29T01:30:00Z"))
        );
        // 00:00 UTC on the fall-back day (03:00 local, the first pass): the 03:30
        // quiet start resolves to its first pass, 00:30 UTC — the next stop. A
        // second-pass reading would answer 01:30 UTC instead.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-10-25T00:00:00Z"),
                &tz,
                &schedule,
                &gap_dreaming
            ),
            Some(fixtures::ts("2026-10-25T00:30:00Z"))
        );
        // Midnight local on the fall-back day's eve (21:00 UTC, still summer time):
        // the 01:00 quiet start (the default config) is 22:00 UTC that same eve.
        let default_dreaming = dreaming();
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-10-24T21:00:00Z"),
                &tz,
                &schedule,
                &default_dreaming
            ),
            Some(fixtures::ts("2026-10-24T22:00:00Z"))
        );
        // 06:00 local on the fall-back day (04:00 UTC, after the fold, UTC+2): the
        // 08:30 morning message is 06:30 UTC in winter time.
        assert_eq!(
            next_due_after(
                fixtures::ts("2026-10-25T04:00:00Z"),
                &tz,
                &schedule,
                &default_dreaming
            ),
            Some(fixtures::ts("2026-10-25T06:30:00Z"))
        );
    }
}
