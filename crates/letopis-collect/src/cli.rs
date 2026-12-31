//! The collector's command line: `letopis-collect run [--dry-run] [--only <source>]`
//! and `letopis-collect status`, with `--config` and `--state` overrides for the two
//! file paths (tests never touch the real home).

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// The collector's command line.
#[derive(Debug, Parser)]
#[command(
    version,
    about = "Reads local sources and uploads passive records to the hub"
)]
pub struct Cli {
    /// Config file (default `~/.config/letopis/collect.toml`).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// State file (default `~/.local/state/letopis/collect.json`).
    #[arg(long, global = true)]
    pub state: Option<PathBuf>,
    /// Do not ask the hub for settings; use only the local file.
    #[arg(long, global = true)]
    pub no_hub_settings: bool,
    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// The subcommands this binary knows.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Reads the sources past the watermark and uploads the records.
    Run {
        /// Print counts and the first 5 hosts; send nothing, write no state.
        #[arg(long)]
        dry_run: bool,
        /// Only read this source (default: every enabled source).
        #[arg(long)]
        only: Option<Source>,
    },
    /// Print the config, sources, watermarks and last run.
    Status,
    /// Imports an unpacked AI-chat or Discord export into the history.
    Import {
        /// The export source.
        source: ExportSource,
        /// The unpacked export: a `conversations*.json` file or the folder holding
        /// them (ChatGPT, Claude); the Discord package folder or its `messages/` folder.
        path: PathBuf,
        /// Print counts; send nothing, need no token.
        #[arg(long)]
        dry_run: bool,
    },
}

/// The chat export sources `import` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExportSource {
    /// A ChatGPT export (`conversations*.json`).
    Chatgpt,
    /// A Claude.ai export (`conversations.json`).
    Claude,
    /// A Discord data package folder.
    Discord,
}

/// The sources the collector knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Source {
    /// Firefox history.
    Firefox,
    /// The configured folders (the document archive).
    Folders,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn run_dry_run_parses() {
        let cli = Cli::try_parse_from(["letopis-collect", "run", "--dry-run"]).expect("parses");
        match cli.command {
            Command::Run { dry_run, only } => {
                assert!(dry_run);
                assert!(only.is_none());
            }
            Command::Status => panic!("expected run"),
            Command::Import { .. } => panic!("expected run"),
        }
    }

    #[test]
    fn run_without_dry_run_parses_with_dry_run_false() {
        let cli = Cli::try_parse_from(["letopis-collect", "run"]).expect("parses");
        match cli.command {
            Command::Run { dry_run, .. } => assert!(!dry_run),
            Command::Status => panic!("expected run"),
            Command::Import { .. } => panic!("expected run"),
        }
    }

    #[test]
    fn global_path_flags_and_only_parse() {
        let cli = Cli::try_parse_from([
            "letopis-collect",
            "--config",
            "/tmp/c.toml",
            "--state",
            "/tmp/s.json",
            "run",
            "--dry-run",
            "--only",
            "firefox",
        ])
        .expect("parses");
        assert_eq!(cli.config.as_deref(), Some(Path::new("/tmp/c.toml")));
        assert_eq!(cli.state.as_deref(), Some(Path::new("/tmp/s.json")));
        match cli.command {
            Command::Run { only, .. } => assert_eq!(only, Some(Source::Firefox)),
            Command::Status => panic!("expected run"),
            Command::Import { .. } => panic!("expected run"),
        }
    }

    #[test]
    fn status_parses() {
        let cli = Cli::try_parse_from(["letopis-collect", "status"]).expect("parses");
        assert!(matches!(cli.command, Command::Status));
    }

    #[test]
    fn unknown_source_is_refused() {
        assert!(Cli::try_parse_from(["letopis-collect", "run", "--only", "chrome"]).is_err());
    }

    #[test]
    fn only_folders_parses() {
        let cli =
            Cli::try_parse_from(["letopis-collect", "run", "--only", "folders"]).expect("parses");
        match cli.command {
            Command::Run { only, .. } => assert_eq!(only, Some(Source::Folders)),
            Command::Status => panic!("expected run"),
            Command::Import { .. } => panic!("expected run"),
        }
    }

    #[test]
    fn import_parses_with_source_path_and_dry_run() {
        let cli = Cli::try_parse_from([
            "letopis-collect",
            "import",
            "claude",
            "/tmp/export",
            "--dry-run",
        ])
        .expect("parses");
        match cli.command {
            Command::Import {
                source,
                path,
                dry_run,
            } => {
                assert_eq!(source, ExportSource::Claude);
                assert_eq!(path, Path::new("/tmp/export"));
                assert!(dry_run);
            }
            Command::Run { .. } | Command::Status => panic!("expected import"),
        }
    }

    #[test]
    fn an_unknown_export_source_is_refused() {
        assert!(Cli::try_parse_from(["letopis-collect", "import", "telegram", "/tmp/x"]).is_err());
        // Discord and ChatGPT parse.
        for name in ["discord", "chatgpt"] {
            let cli =
                Cli::try_parse_from(["letopis-collect", "import", name, "/tmp/x"]).expect("parses");
            assert!(matches!(cli.command, Command::Import { .. }));
        }
    }

    #[test]
    fn no_hub_settings_defaults_off() {
        let cli = Cli::try_parse_from(["letopis-collect", "run"]).expect("parses");
        assert!(!cli.no_hub_settings);
    }

    #[test]
    fn no_hub_settings_parses_before_and_after_the_subcommand() {
        for args in [
            vec!["letopis-collect", "--no-hub-settings", "run"],
            vec!["letopis-collect", "run", "--no-hub-settings"],
        ] {
            let cli = Cli::try_parse_from(args.clone()).expect("parses");
            assert!(cli.no_hub_settings, "{args:?} must parse with the flag on");
        }
    }
}
