//! Contract: the job queue — enqueue, claim, retry, the counts over it
//! and the overview. Split into [`queue`] (the running of jobs), [`state`]
//! (seen, reschedule, active) and [`overview`] (the queue overview) so each
//! file stays under the 500-line rule (R7).

mod overview;
mod queue;
mod state;

pub use overview::{
    an_exhausted_retry_is_failed, overview_counts_a_retrying_job_as_queued_not_failed,
    overview_counts_are_sorted_by_kind, overview_counts_queued_running_done_and_failed,
    overview_cuts_a_long_error_to_500_characters, overview_hides_old_finishes,
    overview_is_empty_for_an_empty_queue,
    overview_lists_failed_newest_first_with_the_error_and_the_limit,
};
pub use queue::{
    a_given_up_job_finishes_at_the_time_given, claim_kind_filter_keeps_lanes_disjoint,
    claim_respects_time_kind_and_lease, enqueue_claim_complete, queued_counts_only_due_jobs,
    queued_since_counts_unfinished_created_after, retry_and_give_up, unique_key_while_queued,
};
pub use state::{
    a_given_up_job_after_a_long_downtime_stays_visible, a_job_whose_last_attempt_died_is_given_up,
    active_counts_queued_and_running, earliest_run_at_after_looks_strictly_ahead,
    reschedule_leaves_attempts_alone, seen_across_states,
};

use crate::fixtures::ts;
use jiff::SignedDuration;
use letopis_core::job::{JobKind, NewJob};

/// A new job of `kind` at `at`: the dummy payload, the unique key when given, and
/// the attempt bound every queue test starts from.
pub(super) fn job(kind: JobKind, at: &str, key: Option<&str>, max_attempts: u32) -> NewJob {
    NewJob {
        kind,
        payload: serde_json::json!({"n": 1}),
        run_at: ts(at),
        unique_key: key.map(str::to_string),
        max_attempts,
    }
}

/// The lease every claim in these tests takes: five minutes.
pub(super) const LEASE: SignedDuration = SignedDuration::from_mins(5);
