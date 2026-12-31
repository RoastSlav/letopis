//! `letopis plugin list|approve|enable|disable|run`. The first four reach the
//! store through the bootstrap only, like `settings`, so they work while the stored overlay is
//! broken; `run` needs the whole config (secrets, intake). The text comes from
//! `letopis_hub::plugins::{admin, run}`; this file parses and prints.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use clap::Subcommand;
use letopis_hub::plugins::run::{RunEnv, run_command};
use letopis_hub::plugins::{NoticeSink, admin};
use letopis_hub::{Hub, NullChat};

use crate::settings_cmd::Session;

/// What `letopis plugin` can do.
#[derive(Debug, Subcommand)]
pub enum PluginAction {
    /// Every plugin in `plugins.dir`: version, enabled, approval, secrets, hosts and jobs.
    List,
    /// Show what a plugin declares and the digest of what is on disk; with `--yes`, approve
    /// exactly that. Nothing is written without `--yes`; then run `letopis settings apply`
    /// (restarts the hub) to start it.
    Approve {
        /// The plugin's name.
        name: String,
        /// Confirm: this plugin, as it is on disk now, may run.
        #[arg(long)]
        yes: bool,
    },
    /// Let the hub run a plugin (it must also be approved); then `letopis settings apply`.
    Enable {
        /// The plugin's name.
        name: String,
    },
    /// Stop the hub running a plugin; then `letopis settings apply`.
    Disable {
        /// The plugin's name.
        name: String,
    },
    /// Run one command the plugin declares, in a process of its own (the hub need not run),
    /// and print its output. Notices it sends are printed on stderr.
    Run {
        /// The plugin's name.
        name: String,
        /// The command, as the manifest declares it.
        command: String,
        /// Arguments for the command.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// One printable line: every control character except `\n` and `\t` is dropped, and
/// with it the bidi controls (U+202A–U+202E, U+2066–U+2069) and the line and
/// paragraph separators (U+2028, U+2029) — `char::is_control` does not know them,
/// and they can turn a line around in a terminal. A plugin's notice and its name
/// both go through this before printing.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| {
            *c == '\n'
                || *c == '\t'
                || (!c.is_control()
                    && !matches!(c, '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

/// The notice line for the terminal: the plugin's name and its text, both
/// printable. The name keeps no `\n` or `\t` at all, so it stays on one
/// line; every further line of the text is indented by two spaces, so a plugin
/// cannot fake a second plugin's notice line.
fn notice_line(plugin: &str, text: &str) -> String {
    let name: String = printable(plugin)
        .chars()
        .filter(|c| *c != '\n' && *c != '\t')
        .collect();
    let mut out = format!("notice from {name}: ");
    for (at, line) in printable(text).split('\n').enumerate() {
        if at > 0 {
            out.push('\n');
            out.push_str("  ");
        }
        out.push_str(line);
    }
    out
}

/// Notices of a command run from the command line go to stderr, not to the home channels.
struct StderrNotices;

#[async_trait]
impl NoticeSink for StderrNotices {
    #[allow(
        clippy::print_stderr,
        reason = "a command run from the command line reports the plugin's notices on stderr"
    )]
    async fn deliver(&self, plugin: &str, text: &str) -> Result<(), String> {
        eprintln!("{}", notice_line(plugin, text));
        Ok(())
    }
}

/// Builds the hub like every command that needs the whole config, without the startup
/// price refresh: a plugin run writes no job.
#[allow(
    clippy::print_stderr,
    reason = "the CLI reports a stored-settings fallback on stderr"
)]
async fn build_hub(config_path: &str) -> anyhow::Result<Hub> {
    let loaded = letopis_hub::settings::load_config(Path::new(config_path)).await?;
    if let Some(reason) = &loaded.report.fallback {
        eprintln!("warning: the stored settings failed, using the last good ones: {reason}");
    }
    Ok(Hub::build_from_without_refresh(loaded, Arc::new(NullChat)).await?)
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `plugin` action.
pub async fn run(config_path: &str, action: PluginAction) -> anyhow::Result<()> {
    if let PluginAction::Run {
        name,
        command,
        args,
    } = action
    {
        let hub = build_hub(config_path).await?;
        let env = RunEnv::from_hub(&hub);
        let out = run_command(&env, &name, &command, args, Arc::new(StderrNotices)).await?;
        println!("{}", out.trim_end());
        return Ok(());
    }
    let session = Session::open(config_path).await?;
    let ctx = session.ctx();
    let approvals = session.store();
    let text = match action {
        PluginAction::List => admin::list(&ctx, approvals).await?,
        PluginAction::Approve { name, yes } => {
            admin::approve(&ctx, approvals, &name, yes, "Re-run with --yes to confirm.").await?
        }
        PluginAction::Enable { name } => admin::set_enabled(&ctx, &name, true).await?,
        PluginAction::Disable { name } => admin::set_enabled(&ctx, &name, false).await?,
        PluginAction::Run { .. } => return Ok(()),
    };
    println!("{}", text.trim_end());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Wrap {
        #[command(subcommand)]
        action: PluginAction,
    }

    /// `approve` takes a name and `--yes`; the default is no confirmation.
    #[test]
    fn approve_needs_the_flag_to_confirm() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["plugin"];
            argv.extend_from_slice(args);
            Wrap::try_parse_from(argv).unwrap().action
        };
        assert!(matches!(
            parse(&["approve", "echo"]),
            PluginAction::Approve { yes: false, .. }
        ));
        assert!(matches!(
            parse(&["approve", "echo", "--yes"]),
            PluginAction::Approve { yes: true, .. }
        ));
        assert!(matches!(parse(&["list"]), PluginAction::List));
    }

    /// `run` takes the plugin, the command and the rest as the command's arguments, flags
    /// included.
    #[test]
    fn run_passes_the_rest_to_the_command() {
        let argv = ["plugin", "run", "echo", "hello", "a", "--b", "c"];
        let PluginAction::Run {
            name,
            command,
            args,
        } = Wrap::try_parse_from(argv).unwrap().action
        else {
            panic!("not a run");
        };
        assert_eq!((name.as_str(), command.as_str()), ("echo", "hello"));
        assert_eq!(args, ["a", "--b", "c"]);
    }

    /// A notice keeps its newlines and its text (including non-ASCII), and loses the
    /// escape and the carriage return.
    #[test]
    fn printable_strips_escape_and_carriage_return_but_keeps_newlines_and_text() {
        assert_eq!(printable("a\x1b[2Jb\r\nц"), "a[2Jb\nц");
    }

    /// The bidi controls and the line and paragraph separators go too: `is_control`
    /// does not know them, and they turn a line around in a terminal.
    #[test]
    fn printable_strips_the_bidi_controls_and_the_separators() {
        assert_eq!(
            printable("a\u{202E}b\u{2066}c\u{2028}d\u{2029}e\u{2069}f"),
            "abcdef"
        );
        assert_eq!(printable("tab\tkeeps\n"), "tab\tkeeps\n");
    }

    /// The printed line: the plugin's name and its text both go through `printable`,
    /// so neither can carry a control character into the terminal.
    #[test]
    fn the_notice_line_prints_the_name_and_text_sanitized() {
        assert_eq!(
            notice_line("pl\u{202E}ugin", "a\x1bb"),
            "notice from plugin: ab"
        );
    }

    /// A plugin cannot fake a second plugin's notice: every further line of its text
    /// is printed indented by two spaces, so it never starts at column zero.
    #[test]
    fn a_notice_cannot_fake_a_second_plugin_line() {
        let line = notice_line("echo", "x\nnotice from other: hi");
        let lines: Vec<&str> = line.split('\n').collect();
        assert_eq!(lines[0], "notice from echo: x");
        assert_eq!(lines.len(), 2);
        assert!(
            lines[1].starts_with("  notice from other: hi"),
            "the further line is indented: {lines:?}"
        );
    }

    /// A name with a newline or a tab stays on one line: both are dropped from it
    /// entirely.
    #[test]
    fn a_name_with_a_newline_stays_on_one_line() {
        assert_eq!(notice_line("a\nb\tc", "text"), "notice from abc: text");
    }
}
