//! The run's report: what the run did, for the end summary and the scorecard.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::sim::expect::ExpectResult;

/// One press of the run: the local day it happened on and the message it pressed.
#[derive(Debug, Clone, PartialEq)]
pub struct PressRecord {
    /// The local day, "YYYY-MM-DD".
    pub day: String,
    /// The pressed message's number.
    pub msg: u64,
}

/// What the run did: the end summary's numbers.
#[derive(Debug, Default)]
pub struct Report {
    /// Steps run.
    pub steps: usize,
    /// Messages sent (the recording chat's `send` events).
    pub messages: usize,
    /// Jobs run, by kind.
    pub jobs: BTreeMap<String, u32>,
    /// Job failures (retries), by kind.
    pub job_failures: BTreeMap<String, u32>,
    /// Jobs given up, by kind.
    pub job_given_up: BTreeMap<String, u32>,
    /// Step failures, each naming its step; the run goes on past them.
    pub errors: Vec<String>,
    /// The expectations' results, in order.
    pub expectations: Vec<ExpectResult>,
    /// The presses that hit a card, in order.
    pub presses: Vec<PressRecord>,
    /// Optional presses skipped because no match was found.
    pub skipped_presses: usize,
    /// Clock stops the `until` steps made: scheduled and retry times in the jump,
    /// quarter hours in the `--quarter-steps` walk.
    pub until_stops: usize,
    /// Wall time per step kind — what the run spent running each kind of step.
    pub step_times: BTreeMap<String, Duration>,
    /// Wall time spent in model calls (the sim's timing wrapper).
    pub model_time: Duration,
    /// Job kinds still queued with a past `run_at` that no lane handles, counted:
    /// a missing handler, visible in the summary.
    pub unhandled: BTreeMap<String, u32>,
}

impl Report {
    /// The end summary: steps run, messages sent, jobs run by kind, errors, and the
    /// timing — wall time per step kind and the model-call time.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut out = format!("sim: {} steps, {} messages sent", self.steps, self.messages);
        if self.jobs.is_empty() {
            out.push_str(", no jobs ran");
        } else {
            let jobs: Vec<String> = self
                .jobs
                .iter()
                .map(|(kind, count)| format!("{kind}={count}"))
                .collect();
            out.push_str(&format!(", jobs: {}", jobs.join(", ")));
        }
        if !self.unhandled.is_empty() {
            let kinds: Vec<String> = self
                .unhandled
                .iter()
                .map(|(kind, count)| format!("{kind} ×{count}"))
                .collect();
            out.push_str(&format!(", unhandled: {}", kinds.join(", ")));
        }
        if self.errors.is_empty() {
            out.push_str(", no errors");
        } else {
            out.push_str(&format!(", {} errors:", self.errors.len()));
            for error in &self.errors {
                out.push_str(&format!("\n  {error}"));
            }
        }
        let times: Vec<String> = self
            .step_times
            .iter()
            .map(|(kind, time)| format!("{kind}={}", fmt_duration(*time)))
            .collect();
        out.push_str(&format!(
            "\nsim: step times: {}, model calls: {}",
            times.join(", "),
            fmt_duration(self.model_time)
        ));
        out
    }
}

/// A duration as the report shows it: milliseconds under a second, seconds over.
fn fmt_duration(time: Duration) -> String {
    let millis = millis(time);
    if millis < 1_000 {
        format!("{millis}ms")
    } else {
        format!("{:.1}s", time.as_secs_f64())
    }
}

/// A duration in whole milliseconds, saturated at `u64::MAX`.
pub fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
