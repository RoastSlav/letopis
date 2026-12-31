//! `letopis sim`: the whole run — config in, script and log out.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::build::Hub;
use crate::clock::SimClock;
use crate::recording_chat::RecordingChat;
use crate::sim::fault::{Faults, FaultyChat, wrap_ports};
use crate::sim::scorecard;
use crate::sim::step::{SimError, parse_script};
use crate::sim::timing::{Timing, wrap_timing};

use super::guard::check_database;
use super::report::Report;
use super::{Sim, run_script};

/// Prints the two folders the sim forces at start: the user watches where the run
/// keeps its vault and its files — both next to the log, never where the config says.
#[allow(
    clippy::print_stdout,
    reason = "the sim's start lines tell the owner where the run writes"
)]
fn print_sim_dirs(vault: &Path, data: &Path) {
    println!("sim: vault {}", vault.display());
    println!("sim: data  {}", data.display());
}

/// `letopis sim`: the whole run — config in, script and log out. The guard is the
/// first thing checked: nothing is connected to or written before it passes. The
/// vault and the data dir are forced next to the log before anything is built.
/// `export_vault` is `--export-vault`: false (the sim's default), the run never
/// exports the vault and its lanes carry the no-op instead. `quarter_steps` is
/// `--quarter-steps`: false (the sim's default), `until` jumps the clock to the
/// next stop. `--export-vault` implies `--quarter-steps`: the jump's `next_due_after`
/// knows no export quarter, so a run that wants the exports walks them.
///
/// # Errors
///
/// [`SimError::Guard`] when `--confirm-db` does not match the config's database;
/// [`SimError::Read`] when the script cannot be read; [`SimError::MakeDir`] when a
/// sim folder cannot be created; [`SimError::Script`] when a step is malformed;
/// [`SimError::Hub`] when the hub cannot be built; lane failures stop the run as
/// [`SimError::Engine`]; [`SimError::Store`] or [`SimError::Write`] when the
/// scorecard cannot be read or written.
pub async fn run(
    config_path: &str,
    script_path: &str,
    log_path: &str,
    confirm_db: &str,
    export_vault: bool,
    quarter_steps: bool,
) -> Result<Report, SimError> {
    // The real export runs at its quarter hours; the jump knows no export quarter.
    let quarter_steps = quarter_steps || export_vault;
    // The guard looks at the bootstrap's database url before anything connects: loading the
    // layered config connects and migrates.
    let bootstrap = letopis_config::load_bootstrap(Path::new(config_path))?;
    check_database(bootstrap.database_url.expose(), confirm_db)?;
    let config = crate::settings::load_config(Path::new(config_path))
        .await?
        .config;
    // The notifier stays off in the sim: a copy run never pushes to ntfy, whatever
    // the config carries. The sim never writes outside its own folder either: the
    // vault and the files go next to the log, whatever the config or the environment
    // say — a run on a copy must not touch the user's real vault or data dir.
    let mut config = config;
    config.ntfy = None;
    let log_dir = Path::new(log_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    config.vault.dir = log_dir.join("vault");
    config.general.data_dir = log_dir.join("data");
    for dir in [&config.vault.dir, &config.general.data_dir] {
        std::fs::create_dir_all(dir).map_err(|e| SimError::MakeDir {
            path: dir.clone(),
            source: e,
        })?;
    }
    print_sim_dirs(&config.vault.dir, &config.general.data_dir);
    let script = std::fs::read_to_string(script_path).map_err(|e| SimError::Read {
        path: script_path.into(),
        source: e,
    })?;
    let steps = parse_script(&script, &config.general.time_zone)?;
    let clock = Arc::new(SimClock::new(config.general.time_zone.clone()));
    let chat = Arc::new(RecordingChat::open(clock.clone(), log_path)?);
    // The faults live here: the chat goes to the hub as a `FaultyChat`, the model and
    // transcription ports through the build hook, and the sim arms the same counters
    // from its fault steps. The timing counter lives here too: the build hook wraps
    // the model port over it, and the report reads what the run spent in model calls.
    let faults = Arc::new(Faults::new());
    let timing = Arc::new(Timing::new());
    let faulty_chat = Arc::new(FaultyChat::new(chat.clone(), faults.clone()));
    let hub = Hub::build_with_ports(config, faulty_chat, clock.clone(), |deps| {
        wrap_timing(wrap_ports(deps, faults.clone()), timing.clone())
    })
    .await?;
    let sim = Sim::from_hub(
        hub,
        chat,
        clock,
        faults,
        export_vault,
        quarter_steps,
        timing,
    );
    let report = run_script(&sim, &steps).await?;
    // The scorecard lands next to the log: the run's numbers, in one file and one
    // printed table.
    let scorecard = scorecard::build(&sim.chat, &report, &*sim.deps.store).await?;
    scorecard.write(&log_dir.join("scorecard.json"))?;
    scorecard.print();
    Ok(report)
}
