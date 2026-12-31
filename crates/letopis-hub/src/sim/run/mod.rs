//! The sim runner: the script's steps over the engine, a moved clock and the
//! recording chat. `say`, `press` and `command` set the clock, hand one event to
//! the hub's [`HubHandler`] exactly as Discord does and drain the main lane;
//! `until` jumps the clock to the next stop — the next scheduled time and the
//! earliest queued run — queueing what the scheduler says is due and draining
//! every lane at each stop; the nights, the mornings and the evening reviews
//! happen on their own. `--quarter-steps` keeps the old quarter-hour walk.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use jiff::Timestamp;
use letopis_config::{Dreaming, Schedule};
use letopis_core::chat::ChannelRef;
use letopis_core::job::JobKind;
use letopis_core::ports::Clock;
use letopis_engine::commands::Commands;
use letopis_engine::deps::Deps;
use letopis_engine::intake::Intake;
use letopis_engine::proposals::ProposalCardJob;
use letopis_engine::undo::Undoer;
use letopis_engine::worker::JobHandler;

use crate::build::Hub;
use crate::clock::SimClock;
use crate::handler::HubHandler;
use crate::recording_chat::RecordingChat;

use super::expect::ExpectResult;
use super::fault::{Faults, wrap};
use super::step::{SimError, Step};
use super::timing::Timing;

mod export;
mod guard;
mod lane;
mod report;
mod steps;
mod walk;

pub use guard::check_database;
pub use report::{PressRecord, Report, millis};

use export::without_export;
use lane::{Lane, first_inbound_id, lane};

/// What the sim drives: the engine deps, the recording chat, the two lanes, the
/// handler inbound events go through, the schedule and the dreaming window.
pub struct Sim {
    clock: Arc<SimClock>,
    deps: Deps,
    chat: Arc<RecordingChat>,
    main: Lane,
    dream: Lane,
    handler: Arc<HubHandler>,
    schedule: Schedule,
    dreaming: Dreaming,
    /// Ids for the sim's own messages and interactions, so they stay distinct.
    inbound: AtomicU64,
    /// When the run started: the default `since` of the first expectation.
    started_at: Timestamp,
    /// The expectations' results, for the report and the scorecard.
    expect_results: Mutex<Vec<ExpectResult>>,
    /// When the last expectation ran: the default `since` of the next one.
    last_expect: Mutex<Option<Timestamp>>,
    /// The armed faults: the fault step arms them, the wrapped ports fail through
    /// them.
    faults: Arc<Faults>,
    /// The presses that hit a card, for the report and the scorecard.
    presses: Mutex<Vec<PressRecord>>,
    /// Optional presses skipped because no match was found.
    skipped_presses: Mutex<usize>,
    /// Whether the real vault export runs (`--export-vault`): off, the lanes carry
    /// the no-op instead and the skipped exports leave the counts out.
    run_export_vault: bool,
    /// Whether `until` walks quarter hours (`--quarter-steps`): off, the clock
    /// jumps to the next stop.
    quarter_steps: bool,
    /// The `until` walk's stops: one clock move per loop pass — scheduled and retry
    /// times in the jump, quarter hours in the old walk.
    until_stops: AtomicU64,
    /// The model-call timing counter: the build hook's wrapper adds to it, the
    /// report reads it.
    timing: Arc<Timing>,
}

impl Sim {
    /// A sim over the given parts: the lanes register the handlers they run, the
    /// handler is built over the deps exactly as `serve` builds it. The sim wraps
    /// the deps' model, transcription and chat ports over its own faults, so a
    /// fault step makes the next calls of those ports fail.
    pub fn new(
        clock: Arc<SimClock>,
        deps: Deps,
        chat: Arc<RecordingChat>,
        main: Vec<(JobKind, Arc<dyn JobHandler>)>,
        dream: Vec<(JobKind, Arc<dyn JobHandler>)>,
        schedule: Schedule,
        dreaming: Dreaming,
    ) -> Self {
        let faults = Arc::new(Faults::new());
        Self::with_faults(
            clock,
            wrap(deps, faults.clone()),
            chat,
            main,
            dream,
            schedule,
            dreaming,
            faults,
        )
    }

    /// A sim over parts whose ports are already wrapped over `faults` (see
    /// [`wrap`](super::fault::wrap)): the fault step arms these, and the handler and
    /// lanes fail through them. The sim never exports the vault: the lanes carry the
    /// no-op in place of any `export_vault` handler.
    #[allow(
        clippy::too_many_arguments,
        reason = "the sim's parts, one per port group"
    )]
    pub fn with_faults(
        clock: Arc<SimClock>,
        deps: Deps,
        chat: Arc<RecordingChat>,
        main: Vec<(JobKind, Arc<dyn JobHandler>)>,
        dream: Vec<(JobKind, Arc<dyn JobHandler>)>,
        schedule: Schedule,
        dreaming: Dreaming,
        faults: Arc<Faults>,
    ) -> Self {
        Self::build(
            clock,
            deps,
            chat,
            main,
            dream,
            schedule,
            dreaming,
            faults,
            false,
            false,
            Arc::new(Timing::new()),
        )
    }

    /// The sim over quarter-hour `until` steps (`--quarter-steps`): the old walk,
    /// kept for comparison with the clock jump.
    #[must_use]
    pub fn with_quarter_steps(mut self) -> Self {
        self.quarter_steps = true;
        self
    }

    /// The whole construction: the export skip when the run wants no export, the
    /// lanes over the handlers, the handler over the deps and the sim's state.
    #[allow(
        clippy::too_many_arguments,
        reason = "the sim's parts, one per port group"
    )]
    fn build(
        clock: Arc<SimClock>,
        deps: Deps,
        chat: Arc<RecordingChat>,
        main: Vec<(JobKind, Arc<dyn JobHandler>)>,
        dream: Vec<(JobKind, Arc<dyn JobHandler>)>,
        schedule: Schedule,
        dreaming: Dreaming,
        faults: Arc<Faults>,
        run_export_vault: bool,
        quarter_steps: bool,
        timing: Arc<Timing>,
    ) -> Self {
        let (main, dream) = if run_export_vault {
            (main, dream)
        } else {
            without_export(main, dream)
        };
        let main = lane(deps.clone(), main);
        let dream = lane(deps.clone(), dream);
        // The inbound ids continue where the loaded log left off, so "sim-1" never
        // repeats across runs on one log.
        let first_id = first_inbound_id(&chat);
        let started_at = clock.now();
        Self {
            clock,
            handler: Arc::new(HubHandler::new(
                Intake::new(deps.clone()),
                Commands::new(deps.clone()),
                Undoer::new(deps.clone()),
                // The deps' chat, not the raw recording one: both construction
                // paths put the `FaultyChat` there, so a button reply's send takes
                // the armed fault.
                deps.chat.clone(),
                deps.clone(),
            )),
            deps,
            chat,
            main,
            dream,
            schedule,
            dreaming,
            inbound: AtomicU64::new(first_id),
            started_at,
            expect_results: Mutex::new(Vec::new()),
            last_expect: Mutex::new(None),
            faults,
            presses: Mutex::new(Vec::new()),
            skipped_presses: Mutex::new(0),
            run_export_vault,
            quarter_steps,
            until_stops: AtomicU64::new(0),
            timing,
        }
    }

    /// The sim over a built hub: the lanes as `serve` registers them (mirrored here,
    /// wrapped so every run is counted), the handler over the hub's services, the
    /// schedule and the dreaming window from the config. The hub's ports are already
    /// wrapped over `faults` (the build hook and the [`FaultyChat`](super::fault::FaultyChat)
    /// the run passed as the chat), so nothing is wrapped twice. `export_vault` is
    /// `--export-vault`: false (the sim's default), the lanes carry the no-op in place
    /// of the hub's export handler. `quarter_steps` is `--quarter-steps`: false, the
    /// clock jumps in `until`. `timing` is the counter the build hook's model wrapper
    /// adds to: the report reads it.
    pub fn from_hub(
        hub: Hub,
        chat: Arc<RecordingChat>,
        clock: Arc<SimClock>,
        faults: Arc<Faults>,
        export_vault: bool,
        quarter_steps: bool,
        timing: Arc<Timing>,
    ) -> Self {
        let deps = hub.deps.clone();
        let main: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![
            (JobKind::process_capture(), hub.process),
            (JobKind::check_capture(), hub.check),
            (JobKind::embed(), hub.embed),
            (JobKind::morning(), hub.morning),
            (JobKind::evening_review(), hub.review),
            (JobKind::export_vault(), hub.vault_export),
            (JobKind::pricing_refresh(), hub.pricing_refresh),
            (JobKind::proposals(), hub.proposals),
            (
                JobKind::proposal_card(),
                Arc::new(ProposalCardJob::new(deps.clone())),
            ),
        ];
        let dream: Vec<(JobKind, Arc<dyn JobHandler>)> =
            vec![(JobKind::dream(), hub.dream), (JobKind::tidy(), hub.tidy)];
        let schedule = hub.config.schedule.clone();
        let dreaming = hub.config.dreaming.clone();
        Self::build(
            clock,
            deps,
            chat,
            main,
            dream,
            schedule,
            dreaming,
            faults,
            export_vault,
            quarter_steps,
            timing,
        )
    }

    /// The next id of a sim-made message or interaction.
    fn next_id(&self) -> u64 {
        self.inbound.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The user's channel: the home channel, or a stand-in when the hub knows none.
    fn home(&self) -> ChannelRef {
        self.deps
            .home
            .first()
            .cloned()
            .unwrap_or_else(|| ChannelRef("sim".to_string()))
    }

    /// Drains one lane: `run_once` until no job is due, so the steps' work is done
    /// before the next one. Returns whether it ran any job — the `until` walk's
    /// settle repeats a round while the lanes still have work.
    async fn drain(&self, lane: &Lane) -> Result<bool, SimError> {
        let mut ran = false;
        loop {
            match lane.worker.run_once().await {
                Ok(true) => ran = true,
                Ok(false) => return Ok(ran),
                Err(e) => return Err(SimError::Engine(e)),
            }
        }
    }

    /// The expectations' results, in order, for the report and the scorecard.
    #[must_use]
    pub fn take_expectations(&self) -> Vec<ExpectResult> {
        match self.expect_results.lock() {
            Ok(mut results) => std::mem::take(&mut results),
            Err(_) => Vec::new(),
        }
    }

    /// The presses that hit a card, in order, for the report and the scorecard.
    #[must_use]
    pub fn take_presses(&self) -> Vec<PressRecord> {
        match self.presses.lock() {
            Ok(mut presses) => std::mem::take(&mut presses),
            Err(_) => Vec::new(),
        }
    }

    /// Optional presses skipped because no match was found.
    #[must_use]
    pub fn take_skipped_presses(&self) -> usize {
        match self.skipped_presses.lock() {
            Ok(mut n) => {
                let v = *n;
                *n = 0;
                v
            }
            Err(_) => 0,
        }
    }
}

/// Runs the script's steps in order: every step's failure is collected, named by
/// its step, and the run goes on. Returns the report.
///
/// # Errors
///
/// Never for a step's own failure (those land in [`Report::errors`]); a lane that
/// cannot reach the store stops the run.
pub async fn run_script(sim: &Sim, steps: &[Step]) -> Result<Report, SimError> {
    let mut report = Report::default();
    for (index, step) in steps.iter().enumerate() {
        // The wall time of the step, by its kind: what the run spends on each kind.
        let started = Instant::now();
        let outcome = steps::run_step(sim, step, index + 1).await;
        *report
            .step_times
            .entry(step.kind().to_string())
            .or_default() += started.elapsed();
        if let Err(e) = outcome {
            report.errors.push(format!("step {}: {e}", index + 1));
        }
        report.steps = index + 1;
    }
    report.messages = sim.chat.sends();
    report.expectations = sim.take_expectations();
    report.presses = sim.take_presses();
    report.skipped_presses = sim.take_skipped_presses();
    report.until_stops = sim.until_stops.load(Ordering::Relaxed) as usize;
    report.model_time = sim.timing.duration();
    for lane in [&sim.main, &sim.dream] {
        for count in &lane.counts {
            // The skipped exports leave the counts out: the sim's no-op completed
            // them, and the report says what the run did, not what it skipped.
            if !sim.run_export_vault && count.kind == JobKind::export_vault() {
                continue;
            }
            let kind = count.kind.as_str().to_string();
            let runs = count.runs.load(Ordering::Relaxed);
            let failures = count.failures.load(Ordering::Relaxed);
            let given_up = count.given_up.load(Ordering::Relaxed);
            if runs > 0 {
                *report.jobs.entry(kind.clone()).or_default() += runs;
            }
            if failures > 0 {
                *report.job_failures.entry(kind.clone()).or_default() += failures;
            }
            if given_up > 0 {
                *report.job_given_up.entry(kind).or_default() += given_up;
            }
        }
    }
    // Kinds no lane handles: the due jobs the queue still holds — a missing
    // handler, named in the summary.
    let handled: HashSet<JobKind> = sim
        .main
        .counts
        .iter()
        .chain(sim.dream.counts.iter())
        .map(|count| count.kind.clone())
        .collect();
    let mut unhandled = BTreeMap::new();
    for (kind, count) in sim.deps.store.due_counts(sim.clock.now()).await? {
        if !handled.contains(&kind) {
            unhandled.insert(kind.as_str().to_string(), count);
        }
    }
    report.unhandled = unhandled;
    Ok(report)
}

mod entry;

pub use entry::run;
