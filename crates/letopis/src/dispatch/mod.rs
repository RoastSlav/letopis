//! The command dispatch: one arm per `letopis` subcommand (split from `main.rs` for R7).
//! The arms that do real work are steps in [`steps`]; this one holds the table, the hub
//! builder and the `vocab` texts.

use std::path::Path;
use std::sync::Arc;

use letopis_core::prefs::VocabularyEntry;
use letopis_hub::{Hub, NullChat};

use crate::{
    Cli, Command, captures_cmd, client_cmd, passive_cmd, plugin_cmd, secret_cmd, settings_cmd,
    trust_cmd, web_cmd,
};

mod steps;

/// Runs one `letopis` subcommand: the table maps each to its step.
pub(crate) async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Serve => steps::serve(&cli.config).await?,
        Command::Migrate => steps::migrate(&cli.config).await?,
        Command::Capture { text, follow } => steps::capture(&cli.config, text, follow).await?,
        Command::Captures { action } => {
            let hub = build_hub(&cli.config).await?;
            captures_cmd::run(&hub, action).await?;
        }
        Command::Ask {
            question,
            show_context,
        } => steps::ask(&cli.config, question, show_context).await?,
        Command::Status => steps::status(&cli.config).await?,
        Command::Apply { file, dry_run } => steps::apply(&cli.config, file, dry_run).await?,
        Command::Undo { run } => steps::undo(&cli.config, run).await?,
        Command::Evidence { action } => steps::evidence(&cli.config, action).await?,
        Command::Eval {
            model,
            cases: cases_file,
            json,
            min,
        } => steps::eval(&cli.config, model, cases_file, json, min).await?,
        Command::Sim {
            script,
            log,
            confirm_db,
            export_vault,
            quarter_steps,
        } => {
            steps::sim(
                &cli.config,
                script,
                log,
                confirm_db,
                export_vault,
                quarter_steps,
            )
            .await?
        }
        Command::Vocab { action } => steps::vocab(&cli.config, action).await?,
        Command::Settings { action } => settings_cmd::run(&cli.config, action).await?,
        Command::Trust { provider, yes } => trust_cmd::trust(&cli.config, &provider, yes).await?,
        Command::Untrust { provider } => trust_cmd::untrust(&cli.config, &provider).await?,
        Command::Secret { action } => secret_cmd::run(&cli.config, action).await?,
        Command::Plugin { action } => plugin_cmd::run(&cli.config, action).await?,
        Command::Client { action } => {
            let hub = build_hub(&cli.config).await?;
            client_cmd::run(&hub, action).await?;
        }
        Command::Passive { action } => {
            let hub = build_hub(&cli.config).await?;
            passive_cmd::run(&hub, action).await?;
        }
        Command::Web { action } => web_cmd::run(&cli.config, action).await?,
        Command::Preview {
            what,
            at,
            confirm_db,
        } => steps::preview(&cli.config, what, at, confirm_db).await?,
    }
    Ok(())
}

/// Loads the config and builds the hub over a null chat gateway: the CLI has no channel
/// to send receipts to, it prints them.
#[allow(
    clippy::print_stderr,
    reason = "the CLI warns on stderr when the stored settings fell back to the last good ones"
)]
pub(super) async fn build_hub(config_path: &str) -> anyhow::Result<Hub> {
    let loaded = letopis_hub::settings::load_config(Path::new(config_path)).await?;
    if let Some(reason) = &loaded.report.fallback {
        eprintln!("warning: the stored settings failed, using the last good ones: {reason}");
    }
    Ok(Hub::build_from(loaded, Arc::new(NullChat)).await?)
}

/// The `vocab list` output: one `heard → right` line per entry, or a note when empty.
pub(super) fn vocab_list_text(entries: &[VocabularyEntry]) -> String {
    if entries.is_empty() {
        return "no word fixes\n".to_string();
    }
    entries
        .iter()
        .map(|entry| format!("{} → {}\n", entry.heard, entry.right))
        .collect()
}

/// The `vocab remove` output: whether a row went. Text the fix already rewrote stays.
pub(super) fn vocab_remove_text(heard: &str, removed: bool) -> String {
    if removed {
        format!("removed the word fix for {heard}")
    } else {
        format!("nothing removed: no word fix for {heard}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EvidenceAction;
    use clap::Parser;

    /// A missing word reports that nothing was removed; a found one says it went.
    #[test]
    fn remove_reports_whether_a_row_went() {
        assert_eq!(
            vocab_remove_text("engineer", false),
            "nothing removed: no word fix for engineer"
        );
        assert_eq!(
            vocab_remove_text("engineer", true),
            "removed the word fix for engineer"
        );
    }

    /// The list shows `heard → right` per line, and says so when empty.
    #[test]
    fn list_prints_each_pair() {
        assert_eq!(vocab_list_text(&[]), "no word fixes\n");
        let entries = [VocabularyEntry {
            heard: "kubernetis".into(),
            right: "Kubernetes".into(),
        }];
        assert_eq!(vocab_list_text(&entries), "kubernetis → Kubernetes\n");
    }

    /// `letopis undo` parses with and without a run.
    #[test]
    fn undo_parses_with_and_without_a_run() {
        let cli = Cli::try_parse_from(["letopis", "undo"]).expect("parses");
        assert!(matches!(cli.command, Command::Undo { run: None }));
        let cli = Cli::try_parse_from(["letopis", "undo", "abc1234"]).expect("parses");
        match cli.command {
            Command::Undo { run } => assert_eq!(run.as_deref(), Some("abc1234")),
            other => panic!("expected undo, got {other:?}"),
        }
    }

    /// `letopis evidence repair` parses with and without `--yes` and `--show-sensitive`.
    #[test]
    fn evidence_repair_parses_with_and_without_yes() {
        let cli = Cli::try_parse_from(["letopis", "evidence", "repair"]).expect("parses");
        assert!(matches!(
            cli.command,
            Command::Evidence {
                action: EvidenceAction::Repair {
                    yes: false,
                    show_sensitive: false,
                }
            }
        ));
        let cli =
            Cli::try_parse_from(["letopis", "evidence", "repair", "--yes", "--show-sensitive"])
                .expect("parses");
        assert!(matches!(
            cli.command,
            Command::Evidence {
                action: EvidenceAction::Repair {
                    yes: true,
                    show_sensitive: true,
                }
            }
        ));
    }
}
