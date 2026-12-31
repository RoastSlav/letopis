//! Sync: fetching an account's balances and transactions and keeping the local copy true.
//! `ingest` gives rows their identity and stores them, `reconcile` matches pending rows with
//! their booked twins and ages out pending rows the bank stopped returning, `run` walks the
//! pages and keeps the cursor, `budget` counts the day's fetches per account, `errors` says
//! what a provider failure means for the run, `notices` texts the user's consent notices,
//! `money_in` turns booked credits into captures and `batch` runs one pass over the
//! accounts. Every function takes `now`; none reads a clock.

mod batch;
mod budget;
mod errors;
mod ingest;
mod lock;
mod money_in;
mod notices;
mod reconcile;
mod run;

pub use batch::{
    CollectSink, HostSink, Outcome, Sink, Target, run_batch, sweep_reauth_notices, targets,
};
pub use budget::{JOB_FETCH_LIMIT, MANUAL_FETCH_LIMIT, Skip, mark_interrupted, take_fetch};
pub use errors::{Action, action_for, apply_pause, mark_reauth, mark_reauth_notified};
pub use ingest::{Counts, Seen, fingerprint, ingest_page, normalise};
pub use lock::SyncLock;
pub use money_in::{Captures, HostCaptures, MoneyIn, from_config};
pub use notices::{THRESHOLDS, expiry_text, expiry_threshold, mark_thresholds, reauth_text};
pub use reconcile::age_out_pending;
pub use run::{SyncError, SyncReport, sync_account};
