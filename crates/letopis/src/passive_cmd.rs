//! `letopis passive`: stats, forget and restore of the passive records. The
//! logic is in [`letopis_hub::passive`]; this file is the command line over it.

use std::collections::BTreeMap;
use std::path::Path;

use clap::Subcommand;
use letopis_core::passive::PassiveKind;
use letopis_hub::Hub;
use letopis_hub::passive::{ForgetOutcome, PassiveReport, RestoreOutcome};

/// What `letopis passive` can do.
#[derive(Debug, Subcommand)]
pub enum PassiveAction {
    /// How much passive data there is: the total, the newest client and the counts per
    /// client and kind.
    Stats,
    /// Forget everything one client sent. Without `--yes` only the count prints; with
    /// it the rows are written to a file under `<data_dir>/passive-forgotten/` first,
    /// then deleted. `--location` narrows to one exact source (chatgpt, claude.ai,
    /// discord).
    Forget {
        /// The client's name.
        #[arg(long, value_name = "NAME")]
        client: String,
        /// Only this kind: visit, file or chat.
        #[arg(long, value_name = "KIND")]
        kind: Option<PassiveKind>,
        /// Only this exact location (chatgpt, claude.ai, discord).
        #[arg(long, value_name = "LOCATION")]
        location: Option<String>,
        /// Confirm: write the rows to a file, then delete them.
        #[arg(long)]
        yes: bool,
    },
    /// Put records back from a file `forget --yes` wrote.
    Restore {
        /// The jsonl file.
        file: String,
    },
}

#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
/// Runs one `passive` action against the hub's store.
pub async fn run(hub: &Hub, action: PassiveAction) -> anyhow::Result<()> {
    match action {
        PassiveAction::Stats => {
            let report = letopis_hub::passive::stats(&hub.store).await?;
            print!("{}", stats_text(&report));
        }
        PassiveAction::Forget {
            client,
            kind,
            location,
            yes,
        } => {
            let dir = hub
                .config
                .general
                .data_dir
                .join(letopis_hub::passive::FORGOTTEN_DIR);
            let outcome = letopis_hub::passive::forget(
                &hub.store,
                hub.deps.clock.as_ref(),
                &dir,
                &client,
                kind,
                location.as_deref(),
                yes,
            )
            .await?;
            print!(
                "{}",
                forget_text(&client, kind, location.as_deref(), &outcome)
            );
        }
        PassiveAction::Restore { file } => {
            let outcome = letopis_hub::passive::restore(
                &hub.store,
                hub.deps.clock.as_ref(),
                Path::new(&file),
            )
            .await?;
            print!("{}", restore_text(&outcome));
        }
    }
    Ok(())
}

/// The `passive stats` output: the totals, then one line per client with its kind
/// counts; "no passive records" when there are none.
fn stats_text(report: &PassiveReport) -> String {
    if report.stats.count == 0 {
        return "no passive records\n".to_string();
    }
    let mut out = format!("total: {}\n", report.stats.count);
    if let Some((client, at)) = &report.stats.last {
        out.push_str(&format!("last: {client} {at}\n"));
    }
    for (client, kinds) in per_client(&report.per_client_kind) {
        out.push_str(&format!("{client}: {kinds}\n"));
    }
    out
}

/// The counts of one client, grouped from the sorted map: `chat=1 visit=2`.
fn per_client(map: &BTreeMap<(String, &'static str), u64>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for ((client, kind), count) in map {
        match out.last_mut() {
            Some((last, text)) if last == client => text.push_str(&format!(" {kind}={count}")),
            _ => out.push((client.clone(), format!("{kind}={count}"))),
        }
    }
    out
}

/// The `passive forget` output: what would go without `--yes`; what went, where the
/// rows are and how to put them back with it.
fn forget_text(
    client: &str,
    kind: Option<PassiveKind>,
    location: Option<&str>,
    outcome: &ForgetOutcome,
) -> String {
    let mut filters = String::new();
    if let Some(kind) = kind {
        filters.push_str(&format!(" kind={kind}"));
    }
    if let Some(location) = location {
        filters.push_str(&format!(" location={location}"));
    }
    match &outcome.file {
        Some(file) => format!(
            "forgot {} of {client}{filters}\nrows written to {}; put them back with: letopis passive restore {}\n",
            records(outcome.deleted),
            file.display(),
            file.display()
        ),
        None if outcome.matched == 0 => {
            format!("nothing to forget: no records of {client}{filters}\n")
        }
        None => format!(
            "{} of {client}{filters} would go. Re-run with --yes to forget them.\n",
            records(outcome.matched)
        ),
    }
}

/// The `passive restore` output: the rows put back and the upsert totals.
fn restore_text(outcome: &RestoreOutcome) -> String {
    format!(
        "restored {} (inserted {}, updated {}, unchanged {})\n",
        records(outcome.rows),
        outcome.counts.inserted,
        outcome.counts.updated,
        outcome.counts.unchanged
    )
}

/// `1 record` / `N records`.
fn records(n: u64) -> String {
    if n == 1 {
        "1 record".to_string()
    } else {
        format!("{n} records")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use letopis_core::passive::{PassiveStats, UpsertCounts};
    use std::path::PathBuf;

    /// The CLI parser over the actions, so the tests parse like the binary does.
    #[derive(Debug, Parser)]
    struct Wrap {
        #[command(subcommand)]
        action: PassiveAction,
    }

    fn ts() -> jiff::Timestamp {
        "2026-12-19T13:00:00Z".parse().unwrap()
    }

    #[test]
    fn stats_text_shows_totals_and_counts_per_client() {
        let report = PassiveReport {
            stats: PassiveStats {
                count: 4,
                last: Some(("desktop".into(), ts())),
            },
            per_client_kind: BTreeMap::from([
                (("desktop".to_string(), "chat"), 1),
                (("desktop".to_string(), "visit"), 2),
                (("laptop".to_string(), "chat"), 1),
            ]),
        };
        assert_eq!(
            stats_text(&report),
            "total: 4\nlast: desktop 2026-12-19T13:00:00Z\ndesktop: chat=1 visit=2\nlaptop: chat=1\n"
        );
    }

    #[test]
    fn stats_text_says_so_when_there_are_no_records() {
        let empty = PassiveReport {
            stats: PassiveStats {
                count: 0,
                last: None,
            },
            per_client_kind: BTreeMap::new(),
        };
        assert_eq!(stats_text(&empty), "no passive records\n");
    }

    #[test]
    fn forget_text_reports_the_count_then_the_file() {
        let asked = ForgetOutcome {
            matched: 2,
            file: None,
            deleted: 0,
        };
        assert_eq!(
            forget_text("desktop", Some(PassiveKind::Chat), Some("chatgpt"), &asked),
            "2 records of desktop kind=chat location=chatgpt would go. Re-run with --yes to forget them.\n"
        );
        let none = ForgetOutcome {
            matched: 0,
            file: None,
            deleted: 0,
        };
        assert_eq!(
            forget_text("desktop", None, None, &none),
            "nothing to forget: no records of desktop\n"
        );
        let done = ForgetOutcome {
            matched: 1,
            file: Some(PathBuf::from("/data/passive-forgotten/x.jsonl")),
            deleted: 1,
        };
        let text = forget_text("desktop", Some(PassiveKind::Chat), None, &done);
        assert!(
            text.starts_with("forgot 1 record of desktop kind=chat\n"),
            "{text}"
        );
        assert!(
            text.contains("rows written to /data/passive-forgotten/x.jsonl"),
            "{text}"
        );
        assert!(
            text.contains("letopis passive restore /data/passive-forgotten/x.jsonl"),
            "{text}"
        );
    }

    #[test]
    fn restore_text_shows_the_rows_and_the_upsert_totals() {
        let outcome = RestoreOutcome {
            rows: 3,
            counts: UpsertCounts {
                inserted: 2,
                updated: 1,
                unchanged: 0,
            },
        };
        assert_eq!(
            restore_text(&outcome),
            "restored 3 records (inserted 2, updated 1, unchanged 0)\n"
        );
    }

    /// `forget` without `--client` is refused by the parser; with it, every flag
    /// parses (fix 3).
    #[test]
    fn forget_without_client_is_refused() {
        assert!(Wrap::try_parse_from(["passive", "forget"]).is_err());
        let action = Wrap::try_parse_from([
            "passive",
            "forget",
            "--client",
            "desktop",
            "--kind",
            "chat",
            "--location",
            "chatgpt",
            "--yes",
        ])
        .unwrap()
        .action;
        assert!(matches!(
            action,
            PassiveAction::Forget {
                client,
                kind: Some(PassiveKind::Chat),
                location: Some(l),
                yes: true,
            } if client == "desktop" && l == "chatgpt"
        ));
    }
}
