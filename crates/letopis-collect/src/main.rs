//! The `letopis-collect` binary: parses the CLI, loads config and state, dispatches.
//! Thin on purpose — all logic is in the lib, and every printed line goes through the
//! output module. `main` returns an [`ExitCode`]; nothing panics.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use letopis_collect::{self, cli, config, hub_settings, output, state, tls};

/// The retry backoff for a failed batch: 2 s, then 8 s, then 30 s.
const BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(8),
    Duration::from_secs(30),
];

/// The panic hook: one line per panic on stderr — the thread and the place, never the
/// payload, which can quote the user's text. A closed stderr is ignored, not a
/// panic of its own. Unwinding and the exit code stay.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let (file, line) = match info.location() {
            Some(location) => (location.file(), location.line()),
            None => ("<unknown>", 0),
        };
        let _ = writeln!(std::io::stderr(), "{}", panic_line(name, file, line));
    }));
}

/// One panic line: the thread and the place, never the payload.
fn panic_line(thread: &str, file: &str, line: u32) -> String {
    format!("panic in {thread} at {file}:{line}")
}

fn main() -> ExitCode {
    install_panic_hook();
    let cli = match cli::Cli::try_parse() {
        Ok(cli) => cli,
        // `--help` and `--version` arrive as errors that belong on stdout.
        Err(e) if !e.use_stderr() => {
            return match e.print() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        Err(e) => {
            output::err_line(&e.to_string());
            return ExitCode::FAILURE;
        }
    };
    // reqwest is built without a crypto provider (R10): install ring before any
    // client is built.
    tls::ring_provider();
    let Some(home_var) = std::env::var_os("HOME") else {
        output::err_line("HOME is not set");
        return ExitCode::FAILURE;
    };
    let home = PathBuf::from(home_var);
    let config_path = cli
        .config
        .clone()
        .unwrap_or_else(|| home.join(".config/letopis/collect.toml"));
    let state_path = cli
        .state
        .clone()
        .unwrap_or_else(|| home.join(".local/state/letopis/collect.json"));
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        output::err_line("cannot start the async runtime");
        return ExitCode::FAILURE;
    };
    rt.block_on(run(&cli, &home, &config_path, &state_path))
}

/// Dispatches the subcommand: `status` prints the report; `run` reads the sources and
/// either reports what they hold (`--dry-run`) or uploads them; `import` reads one
/// unpacked chat export.
async fn run(cli: &cli::Cli, home: &Path, config_path: &Path, state_path: &Path) -> ExitCode {
    match &cli.command {
        cli::Command::Status => {
            let Some((config, state)) = load(config_path, state_path, home) else {
                return ExitCode::FAILURE;
            };
            for line in letopis_collect::status_text(&config, &state).lines() {
                output::line(line);
            }
            ExitCode::SUCCESS
        }
        cli::Command::Import {
            source,
            path,
            dry_run,
        } => {
            // Import needs no state and no token on a dry run; the config is enough.
            let Some((config, _state)) = load(config_path, state_path, home) else {
                return ExitCode::FAILURE;
            };
            match letopis_collect::import::import(&config, *source, path, &BACKOFF, *dry_run).await
            {
                Ok(report) => {
                    let name = source_name(*source);
                    let lines = if report.dry_run {
                        output::import_dry_run_lines(name, &report.summary)
                    } else {
                        output::import_run_lines(name, &report.outcome, &report.summary)
                    };
                    for line in lines {
                        output::line(&line);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    output::err_line(&e.to_string());
                    ExitCode::FAILURE
                }
            }
        }
        cli::Command::Run { dry_run, only } => {
            // `--only` picks one source; no flag runs every enabled source.
            let Some((config, state)) = load(config_path, state_path, home) else {
                return ExitCode::FAILURE;
            };
            // The hub's settings override the file's; a run that cannot learn them
            // stops before it reads any source and sends nothing (a dry run sends
            // nothing anyway and goes on with the local file).
            let (config, outcome) = hub_settings::resolve(config, home, !cli.no_hub_settings).await;
            let line = output::settings_line(&outcome, *dry_run);
            if hub_settings::failed(&outcome) {
                // Failure lines go to stderr like the other failures, and the cause
                // a token or CA problem carries comes after the settings line.
                output::err_line(&line);
                if let Some(detail) = hub_settings::detail(&outcome) {
                    output::err_line(&detail);
                }
            } else {
                output::line(&line);
            }
            if hub_settings::stops(&outcome, *dry_run) {
                return ExitCode::FAILURE;
            }
            if *dry_run {
                match letopis_collect::dry_run(&config, &state, home, None, *only).await {
                    Ok(report) => {
                        for line in output::dry_run_lines(&report) {
                            output::line(&line);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        output::err_line(&e.to_string());
                        ExitCode::FAILURE
                    }
                }
            } else {
                match letopis_collect::run(&config, &state, home, state_path, &BACKOFF, None, *only)
                    .await
                {
                    Ok(report) => {
                        for line in output::run_lines(&report) {
                            output::line(&line);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        output::err_line(&e.to_string());
                        ExitCode::FAILURE
                    }
                }
            }
        }
    }
}

/// The export source as printed: the export's own name.
fn source_name(source: cli::ExportSource) -> &'static str {
    match source {
        cli::ExportSource::Chatgpt => "chatgpt",
        cli::ExportSource::Claude => "claude",
        cli::ExportSource::Discord => "discord",
    }
}

/// Loads config and state; prints the first error and returns `None` when either fails.
fn load(
    config_path: &Path,
    state_path: &Path,
    home: &Path,
) -> Option<(config::CollectConfig, state::State)> {
    let config = match config::load(config_path, home) {
        Ok(config) => config,
        Err(e) => {
            output::err_line(&e.to_string());
            return None;
        }
    };
    let state = match state::load(state_path) {
        Ok(state) => state,
        Err(e) => {
            output::err_line(&e.to_string());
            return None;
        }
    };
    Some((config, state))
}

#[cfg(test)]
mod tests {
    use super::panic_line;

    /// The line names the thread and the place, and takes no payload at all.
    #[test]
    fn the_line_names_the_thread_and_the_place() {
        assert_eq!(
            panic_line("reader", "src/main.rs", 3),
            "panic in reader at src/main.rs:3"
        );
    }
}
