//! The serve lanes (split from `serve.rs` for R7): one worker per lane, so a long
//! golden-set run or a slow dream never holds up the user's captures.

use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use letopis_config::Dreaming;
use letopis_core::job::JobKind;
use letopis_engine::api_session::FileSession;
use letopis_engine::check::CheckCapture;
use letopis_engine::deps::Deps;
use letopis_engine::describe_images::DescribeImages;
use letopis_engine::dream::Dream;
use letopis_engine::embed::EmbedItems;
use letopis_engine::morning::Morning;
use letopis_engine::process::ProcessCapture;
use letopis_engine::proposals::{ProposalCardJob, Proposals};
use letopis_engine::review::EveningReview;
use letopis_engine::tidy::Tidy;
use letopis_engine::vault_export::ExportVault;
use letopis_engine::worker::Worker;

use crate::eval;
use crate::plugins::{PluginJob, PluginRegistry};
use crate::pricing::PriceRefresh;

/// The main lane: the interactive and daily jobs, one at a time.
/// Eval is **not** on this lane: it has its own, so a long
/// golden set never blocks the user's captures.
#[allow(
    clippy::too_many_arguments,
    reason = "the parts the main lane runs with; fewer would mean a struct that only serves here"
)]
pub(super) fn main_lane(
    deps: Deps,
    process: Arc<ProcessCapture>,
    check: Arc<CheckCapture>,
    embed: Arc<EmbedItems>,
    morning: Arc<Morning>,
    review: Arc<EveningReview>,
    vault_export: Arc<ExportVault>,
    pricing_refresh: Arc<PriceRefresh>,
    proposals: Arc<Proposals>,
    session_idle: SignedDuration,
) -> Worker {
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::process_capture(), process);
    worker.register(JobKind::check_capture(), check);
    worker.register(JobKind::embed(), embed);
    worker.register(JobKind::morning(), morning);
    worker.register(JobKind::evening_review(), review);
    worker.register(JobKind::export_vault(), vault_export);
    worker.register(JobKind::pricing_refresh(), pricing_refresh);
    worker.register(JobKind::proposals(), proposals);
    // An assistant session's owner messages, filed once it has been quiet.
    worker.register(
        JobKind::file_session(),
        Arc::new(FileSession::new(deps.clone(), session_idle)),
    );
    // An image whose description failed gets its own retry job: one per
    // capture, described again at the capture's current sensitivity.
    worker.register(
        JobKind::describe_images(),
        Arc::new(DescribeImages::new(deps.clone())),
    );
    // One card per job: a failed card retries alone, keyed per day so neither
    // the morning job nor this worker doubles it.
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps)),
    );
    worker
}

/// The eval lane: the golden-set run — queued by the startup
/// check when the quick-pass config changed, and by `/eval` on demand. Its own
/// worker with a [`EVAL_TIMEOUT`] handler timeout: the default 9 minutes would
/// kill a full set mid-run and retry the whole thing (double spend), and the
/// run needs the room anyway. One attempt (`max_attempts: 1` at enqueue): a
/// rerun is the user's `/eval`, not the queue's retry.
pub(super) fn eval_lane(deps: Deps) -> Worker {
    let mut worker = Worker::new(deps.clone())
        .with_lease(EVAL_LEASE)
        .with_timeout(EVAL_TIMEOUT);
    worker.register(
        JobKind::eval(),
        Arc::new(letopis_engine::eval::EvalJob::new(
            deps,
            eval::scratch_stores(),
        )),
    );
    worker
}

/// The plugin lane: manifest jobs, one at a time. A sync can run for minutes; on the
/// main lane it would hold up the user's filing. The default 10-minute lease and 9-minute
/// timeout hold the handler's own 8-minute limit.
pub(super) fn plugin_lane(deps: Deps, plugins: Arc<PluginRegistry>) -> Worker {
    let mut worker = Worker::new(deps.clone());
    worker.register(
        JobKind::plugin_job(),
        Arc::new(PluginJob::new(plugins, deps)),
    );
    worker
}

/// The dream lane: the dream run and old tidy jobs. The dream can
/// run for `max_minutes`; the worker's default 9-minute handler timeout would
/// kill it mid-night and re-run it. The lane's timeout is the budget plus a
/// margin (config validation caps max_minutes at 240), and its
/// lease outlives the timeout by five minutes: a second
/// hub must not claim a dream whose handler may still be running. The lease is
/// set first, so the builder never sees the unsafe default against the long
/// timeout.
pub(super) fn dream_lane(
    deps: Deps,
    dream: Arc<Dream>,
    tidy: Arc<Tidy>,
    dreaming: &Dreaming,
) -> Worker {
    let mut worker = Worker::new(deps);
    worker.register(JobKind::dream(), dream);
    worker.register(JobKind::tidy(), tidy);
    let dream_timeout_secs = dreaming.max_minutes.saturating_add(15).saturating_mul(60);
    let dream_lease_secs =
        i64::try_from(dreaming.max_minutes.saturating_add(20).saturating_mul(60))
            .unwrap_or(i64::MAX);
    worker
        .with_lease(SignedDuration::from_secs(dream_lease_secs))
        .with_timeout(Duration::from_secs(dream_timeout_secs))
}

/// The eval lane's handler timeout: 60 minutes — a golden set
/// with a slow provider runs far longer than the default 9 minutes.
const EVAL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// The eval lane's lease: five minutes above the timeout, as
/// the dream lane's is — a second hub must not claim a run whose handler may
/// still be running.
const EVAL_LEASE: SignedDuration = SignedDuration::from_secs(65 * 60);
