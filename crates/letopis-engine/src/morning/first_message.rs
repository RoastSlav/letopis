//! The first-message morning trigger: the morning job enqueued beside the
//! reply to the first message of the local day.

use crate::deps::Deps;
use jiff::Timestamp;
use jiff::civil::Time;
use letopis_core::capture::Capture;
use letopis_core::job::{JobKind, NewJob};

/// How many attempts a morning job gets before the queue gives up.
const MAX_ATTEMPTS: u32 = 3;
/// How many captures of the day the first-message check reads. A personal system does
/// not save more in a day; past this the oldest of the day may be missed, which only
/// delays the trigger — the scheduled job still runs.
const DAY_SCAN: u32 = 500;

/// Whether `time` lies in the window `[start, end)`; a window with `start > end` wraps
/// midnight, and one with `start == end` is empty.
fn in_window(time: Time, start: Time, end: Time) -> bool {
    if start <= end {
        start <= time && time < end
    } else {
        time >= start || time < end
    }
}

/// Enqueues today's morning job when `capture` is the first message of the local day
/// and `deps.morning_on_first_message` is set: the message rides with the
/// reply to the first message, whichever comes first with the scheduled job. Not
/// inside `deps.quiet_hours`: a message at 02:55 does not start the day.
///
/// Dedupe is the job queue's: the unique key `morning:<date>` is checked against
/// [`JobQueue::seen`](letopis_core::ports::JobQueue::seen) first — true for any job
/// with that key in any state — and the scheduler enqueues the same key, so the
/// message goes out at most once a day. A failure is logged, not fatal: the scheduled
/// job still covers the day.
pub async fn maybe_enqueue_first_message(deps: &Deps, capture: &Capture, now: Timestamp) {
    if !deps.morning_on_first_message {
        return;
    }
    let tz = deps.clock.time_zone();
    let local = now.to_zoned_datetime(tz.clone());
    // A message in the quiet hours is the user up late, not the day starting: it
    // never triggers the morning (the scheduled job still covers the day).
    if let Some((start, end)) = deps.quiet_hours
        && in_window(local.time(), start, end)
    {
        return;
    }
    let today = local.date();
    let key = format!("morning:{today}");
    match deps.store.seen(&key).await {
        Ok(true) => return, // Today's message is queued or has run.
        Ok(false) => {}
        Err(e) => {
            tracing::error!(
                error = %e, key,
                "could not check the job queue; the first-message morning is skipped"
            );
            return;
        }
    }
    // The start of the local day. A time that cannot be expressed (a DST edge) skips
    // the trigger rather than guessing a day boundary.
    let Ok(day_start) = tz.to_timestamp(Time::midnight().to_datetime(today)) else {
        tracing::warn!(
            "the start of the local day cannot be expressed; the first-message morning is skipped"
        );
        return;
    };
    let todays = match deps.store.recent_captures(day_start, DAY_SCAN).await {
        Ok(todays) => todays,
        Err(e) => {
            tracing::error!(
                error = %e,
                "could not read today's captures; the first-message morning is skipped"
            );
            return;
        }
    };
    // Captures from the quiet hours do not count as the day's first message either:
    // the user's 02:55 voice note must not stand in the way of the 06:10 one.
    let earlier = todays.iter().any(|c| {
        c.id != capture.id
            && c.input.said_at < capture.input.said_at
            && !deps.quiet_hours.is_some_and(|(start, end)| {
                in_window(
                    c.input.said_at.to_zoned_datetime(tz.clone()).time(),
                    start,
                    end,
                )
            })
    });
    if earlier {
        return; // Not the first message of the day.
    }
    if let Err(e) = deps
        .store
        .enqueue(NewJob {
            kind: JobKind::morning(),
            payload: serde_json::json!({}),
            run_at: now,
            unique_key: Some(key),
            max_attempts: MAX_ATTEMPTS,
        })
        .await
    {
        tracing::error!(error = %e, "could not enqueue the morning job");
    }
}
