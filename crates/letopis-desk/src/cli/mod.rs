//! The desk helper's command line: the clap types, the seams every flow runs through
//! ([`Deps`]), the notice collector ([`Flow`]) and the dispatch ([`run`]). The flows
//! themselves live in [`flows`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config;
use crate::notify::{Gated, KEY_ANSWER, KEY_STATUS, Notice, Notifier};
use crate::proc::Procfs;
use crate::spawn::Spawner;

use flows::{failure, resend, start, status, stop, toggle_action};

mod flows;

/// The title of every notice.
pub const TITLE: &str = "Letopis";

/// The desk helper's command line.
#[derive(Debug, Parser)]
#[command(
    version,
    about = "Records the microphone while a key is held and sends it to the hub"
)]
pub struct Cli {
    /// Config file (default `~/.config/letopis/desk.toml`).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Runtime directory (default `$XDG_RUNTIME_DIR/letopis-desk`).
    #[arg(long, global = true)]
    pub runtime_dir: Option<PathBuf>,
    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// The subcommands this binary knows.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Push-to-talk: record while a key is held, send the recording to the hub.
    Ptt {
        /// The push-to-talk action.
        #[command(subcommand)]
        action: PttAction,
    },
    /// Print whether a recording is running and how many recordings are unsent.
    Status,
}

/// The `ptt` actions.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum PttAction {
    /// Start recording.
    Start,
    /// Stop recording and send the recording to the hub.
    Stop,
    /// Stop when a recording is running, start otherwise.
    Toggle,
    /// Send every unsent recording in the outbox, oldest first.
    Resend,
}

/// Everything the flows need from the outside world.
pub struct Deps<'a> {
    /// The process seam: `pw-record`, `kill` and `notify-send` run through it.
    pub spawner: &'a dyn Spawner,
    /// The `/proc` seam: whether a pid is a live recorder.
    pub proc: &'a dyn Procfs,
    /// The notification seam.
    pub notifier: &'a dyn Notifier,
    /// The user's home directory.
    pub home: &'a Path,
    /// `$XDG_RUNTIME_DIR`, when set.
    pub xdg_runtime: Option<OsString>,
    /// `$XDG_STATE_HOME`, when set.
    pub xdg_state: Option<OsString>,
}

/// What one run produced: the exit code, the stdout lines, the stderr lines and the
/// notices shown (the notices went through the notifier already).
pub struct RunOutcome {
    /// The exit code: 0 on success, 1 on any failure.
    pub exit: ExitCode,
    /// The lines for stdout, in order.
    pub out: Vec<String>,
    /// The lines for stderr, in order.
    pub err: Vec<String>,
    /// The notices the run showed, in order.
    pub notices: Vec<Notice>,
}

/// One command's running state: collects the lines and notices, shows them through
/// the gated notifier (`[ptt] notify = false` shows nothing).
pub struct Flow<'a> {
    gated: Gated<'a>,
    out: Vec<String>,
    err: Vec<String>,
    notices: Vec<Notice>,
}

impl<'a> Flow<'a> {
    /// A flow over `gated`.
    pub(crate) fn new(gated: Gated<'a>) -> Self {
        Self {
            gated,
            out: Vec::new(),
            err: Vec::new(),
            notices: Vec::new(),
        }
    }

    /// Shows one status notice (it replaces the previous status bubble), gated by
    /// `[ptt] notify`; the notice is collected either way.
    pub(crate) fn tell(&mut self, body: impl Into<String>) {
        self.notice(KEY_STATUS, body);
    }

    /// Shows one answer notice (it replaces the previous answer bubble, never a
    /// status bubble), gated by `[ptt] notify`; the notice is collected either way.
    pub(crate) fn tell_answer(&mut self, body: impl Into<String>) {
        self.notice(KEY_ANSWER, body);
    }

    fn notice(&mut self, key: &'static str, body: impl Into<String>) {
        let notice = Notice {
            title: TITLE.to_string(),
            body: body.into(),
            key,
        };
        self.notices.push(notice.clone());
        self.gated.show(&notice);
    }

    /// One stdout line.
    pub(crate) fn line(&mut self, text: impl Into<String>) {
        self.out.push(text.into());
    }

    /// One stderr line.
    pub(crate) fn err_line(&mut self, text: impl Into<String>) {
        self.err.push(text.into());
    }

    /// The outcome of a run that succeeded.
    pub(crate) fn done(self) -> RunOutcome {
        RunOutcome {
            exit: ExitCode::SUCCESS,
            out: self.out,
            err: self.err,
            notices: self.notices,
        }
    }

    /// The outcome of a run that failed.
    pub(crate) fn failed(mut self) -> RunOutcome {
        RunOutcome {
            exit: ExitCode::FAILURE,
            out: std::mem::take(&mut self.out),
            err: std::mem::take(&mut self.err),
            notices: std::mem::take(&mut self.notices),
        }
    }
}

/// Runs one command: the exit code, the lines and the notices. Errors go to stderr
/// and to a notification (a key press has no terminal), whatever `[ptt] notify`
/// says.
pub async fn run(cli: &Cli, deps: &Deps<'_>) -> RunOutcome {
    match &cli.command {
        Command::Status => status(cli, deps),
        Command::Ptt { action } => {
            let dir = match config::runtime_dir(cli.runtime_dir.clone(), deps.xdg_runtime.clone()) {
                Ok(dir) => dir,
                // The config is not read yet: the notify flag is unknown, show.
                Err(error) => return failure(deps, true, error.to_string()),
            };
            let outbox = config::outbox_dir(None, deps.xdg_state.clone(), deps.home);
            match action {
                PttAction::Start => start(deps, cli, &dir, &outbox).await,
                PttAction::Stop => stop(deps, cli, &dir, &outbox).await,
                PttAction::Resend => resend(deps, cli, &outbox).await,
                PttAction::Toggle => {
                    if toggle_action(deps.proc, &dir) == PttAction::Stop {
                        stop(deps, cli, &dir, &outbox).await
                    } else {
                        start(deps, cli, &dir, &outbox).await
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parse, or a panic: every test command line is valid.
    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("the command line parses")
    }

    /// A procfs that always answers the same verdict.
    struct FixedProcfs(bool);

    impl Procfs for FixedProcfs {
        fn is_recorder(&self, _pid: u32, _wav: &Path) -> bool {
            self.0
        }
    }

    #[test]
    fn ptt_subcommands_parse() {
        assert_eq!(
            cli(&["letopis-desk", "ptt", "start"]).command,
            Command::Ptt {
                action: PttAction::Start
            }
        );
        assert_eq!(
            cli(&["letopis-desk", "ptt", "stop"]).command,
            Command::Ptt {
                action: PttAction::Stop
            }
        );
        assert_eq!(
            cli(&["letopis-desk", "ptt", "toggle"]).command,
            Command::Ptt {
                action: PttAction::Toggle
            }
        );
        assert_eq!(
            cli(&["letopis-desk", "ptt", "resend"]).command,
            Command::Ptt {
                action: PttAction::Resend
            }
        );
        assert_eq!(cli(&["letopis-desk", "status"]).command, Command::Status);
        // The global flags parse before the subcommand.
        let flagged = cli(&[
            "letopis-desk",
            "--config",
            "/tmp/desk.toml",
            "--runtime-dir",
            "/tmp/run",
            "ptt",
            "start",
        ]);
        assert_eq!(flagged.config.as_deref(), Some(Path::new("/tmp/desk.toml")));
        assert_eq!(flagged.runtime_dir.as_deref(), Some(Path::new("/tmp/run")));
    }

    #[test]
    fn toggle_picks_stop_when_recording_and_start_otherwise() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n").expect("write the pid file");
        // A live recorder on the named wav: toggle stops. Not one: toggle starts.
        assert_eq!(
            toggle_action(&FixedProcfs(true), dir.path()),
            PttAction::Stop
        );
        assert_eq!(
            toggle_action(&FixedProcfs(false), dir.path()),
            PttAction::Start
        );
        // No pid file at all: start.
        let empty = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            toggle_action(&FixedProcfs(true), empty.path()),
            PttAction::Start
        );
    }
}
