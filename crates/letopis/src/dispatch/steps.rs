//! The command steps behind [`super::run`]: one function per subcommand that does real
//! work, split out of the dispatch table for R7. Every step keeps what it printed, in
//! what order, and what it returned.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use letopis_core::capture::CaptureSource;
use letopis_core::chat::Command as ChatCommand;
use letopis_core::item::Sensitivity;
use letopis_core::ports::{GoldenRepo, VocabularyRepo};
use letopis_hub::{Hub, Incoming, NullChat};

use crate::{EvidenceAction, PreviewArg, VocabAction};

use super::{build_hub, vocab_list_text, vocab_remove_text};

/// `letopis serve`: the stored settings, the one hub build over the configured
/// platforms, then the run.
#[allow(
    clippy::print_stderr,
    reason = "the CLI warns on stderr when the stored settings fell back to the last good ones"
)]
pub(super) async fn serve(config: &str) -> anyhow::Result<()> {
    let loaded = letopis_hub::settings::load_config(Path::new(config)).await?;
    if let Some(reason) = &loaded.report.fallback {
        eprintln!("warning: the stored settings failed, using the last good ones: {reason}");
    }
    // The one build: the chat router over the configured platforms goes into the
    // hub here, so `serve` never rebuilds.
    let hub = letopis_hub::serve::chat::build_for_serve(loaded).await?;
    letopis_hub::serve::serve(hub).await?;
    Ok(())
}

/// `letopis migrate`: the migrations only, then one line.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn migrate(config: &str) -> anyhow::Result<()> {
    letopis_hub::settings::migrate_only(Path::new(config)).await?;
    println!("migrations applied");
    Ok(())
}

/// `letopis capture`: save one capture from the command line, file it right away,
/// print the receipt and the answer, and with `--follow` run the queued check now.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn capture(config: &str, text: String, follow: bool) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    let capture = hub
        .intake
        .take(Incoming {
            source: CaptureSource::Cli,
            text,
            uploads: Vec::new(),
            channel: None,
            sensitivity: Sensitivity::Normal,
            message: None,
            source_turns: Vec::new(),
        })
        .await?;
    // Process it right away instead of waiting for the worker; the queued job
    // stays, and a worker skips a capture that is already filed.
    let report = hub.process.process_now(capture.id).await?;
    if report.receipt.is_empty() && report.answer.is_none() {
        println!("saved (nothing to file)");
    }
    if !report.receipt.is_empty() {
        println!("{}", report.receipt);
    }
    if let Some(answer) = report.answer {
        println!("\n{answer}");
    }
    // `--follow`: the check the filing queued runs now, through the same
    // handler the worker uses and with the same payload the queued job carries.
    // Without the flag nothing changes: the job stays for a worker.
    if follow && let Some(payload) = report.check {
        let outcome = hub.check.check(payload).await?;
        if outcome.changes.is_empty() {
            println!("check: no changes");
        }
        for note in &outcome.changes {
            println!("{}", note.line());
        }
        if let Some(question) = outcome.question {
            println!("\n? {question}");
        }
    }
    Ok(())
}

/// `letopis ask`: a synthetic CLI capture, then the answer; `--show-context`
/// prints what the answer was given and done with, before the answer.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn ask(config: &str, question: String, show_context: bool) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    // A synthetic CLI capture: saved like any capture, so the conversation turns
    // point at a real one.
    let capture = hub
        .intake
        .take(Incoming {
            source: CaptureSource::Cli,
            text: question.clone(),
            uploads: Vec::new(),
            channel: None,
            sensitivity: Sensitivity::Normal,
            message: None,
            source_turns: Vec::new(),
        })
        .await?;
    let answer = hub.bayun.answer_full(&capture, &question).await?;
    // `--show-context`: what the answer was given and done with, before
    // the answer itself. Without the flag nothing changes.
    if show_context {
        for entry in &answer.trace {
            println!("{entry}\n");
        }
    }
    println!("{}", answer.text);
    Ok(())
}

/// `letopis status`: the hub's own `status` command, printed as the bot would.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn status(config: &str) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    let reply = hub
        .commands
        .run(&ChatCommand {
            name: "status".to_string(),
            options: Vec::new(),
        })
        .await?;
    println!("{}", reply.text);
    Ok(())
}

/// `letopis apply`: read the reviewed plan file and apply it as one logged,
/// undoable run; `--dry-run` prints the plan's lines and writes nothing.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn apply(config: &str, file: String, dry_run: bool) -> anyhow::Result<()> {
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading the plan file {file}"))?;
    let hub = build_hub(config).await?;
    let outcome = letopis_hub::apply_plan::run(&hub.deps, &text, dry_run).await?;
    for line in outcome.lines {
        println!("{line}");
    }
    if let Some(run) = outcome.run {
        println!("run {run} — undo it with /undo");
    }
    Ok(())
}

/// `letopis undo`: undo one run by its id, or list the latest runs.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn undo(config: &str, run: Option<String>) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    let text = letopis_hub::runs::undo(&hub.deps, run.as_deref()).await?;
    println!("{}", text.trim_end_matches('\n'));
    Ok(())
}

/// `letopis evidence repair`: the evidence an undone pre-run left attached;
/// `--yes` removes it as one logged, undoable run, nothing is written without it.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn evidence(config: &str, action: EvidenceAction) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    let (yes, show_sensitive) = match action {
        EvidenceAction::Repair {
            yes,
            show_sensitive,
        } => (yes, show_sensitive),
    };
    let text = letopis_hub::runs::repair_evidence(&hub.deps, yes, show_sensitive).await?;
    println!("{}", text.trim_end_matches('\n'));
    Ok(())
}

/// `letopis eval`: the golden set through the quick pass, every case on a fresh
/// scratch store; `--model` scores one model against them instead of the
/// configured quick-pass model. Exits 1 below `--min`.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn eval(
    config: &str,
    model: Option<String>,
    cases_file: Option<String>,
    json: bool,
    min: Option<f64>,
) -> anyhow::Result<()> {
    let mut loaded = letopis_hub::settings::load_config(Path::new(config)).await?;
    let config = &mut loaded.config;
    // The `--model` override: this process only files golden cases, so
    // the quick-pass chain's providers take the override model: a
    // candidate model is scored before it becomes the default.
    if let Some(model) = &model {
        for name in &config.roles.quick_pass {
            match config.providers.get_mut(name) {
                Some(letopis_config::Provider::OpenAi { model: m, .. }) => {
                    *m = model.clone();
                }
                Some(letopis_config::Provider::Codex { model: m, .. }) => {
                    *m = Some(model.clone());
                }
                None => {}
            }
        }
    }
    let hub = Hub::build_from(loaded, Arc::new(NullChat)).await?;
    let cases = if let Some(path) = &cases_file {
        letopis_hub::eval::load_cases(Path::new(path)).map_err(anyhow::Error::msg)?
    } else {
        hub.store.golden_cases().await?
    };
    let report =
        letopis_hub::eval::run(&hub.deps, &cases, &letopis_hub::eval::scratch_stores()).await;
    if json {
        println!("{}", letopis_hub::eval::render_json(&report));
    } else {
        println!("{}", letopis_hub::eval::render_table(&report));
    }
    // The exit code is 0 always; `--min` makes it 1 below the score.
    if let Some(min) = min
        && letopis_hub::eval::is_below(&report, min)
    {
        std::process::exit(1);
    }
    Ok(())
}

/// `letopis sim`: play days of use on a copy, with a moved clock and the
/// owner's messages; the scorecard goes to `--log`.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn sim(
    config: &str,
    script: String,
    log: String,
    confirm_db: String,
    export_vault: bool,
    quarter_steps: bool,
) -> anyhow::Result<()> {
    let report = letopis_hub::sim::run(
        config,
        &script,
        &log,
        &confirm_db,
        export_vault,
        quarter_steps,
    )
    .await?;
    println!("{}", report.summary());
    Ok(())
}

/// `letopis vocab`: print every word fix, or forget one. Text the fix already
/// rewrote is not changed back.
#[allow(
    clippy::print_stdout,
    reason = "the CLI prints its results on stdout; that is its job"
)]
pub(super) async fn vocab(config: &str, action: VocabAction) -> anyhow::Result<()> {
    let hub = build_hub(config).await?;
    match action {
        VocabAction::List => {
            let text = vocab_list_text(&hub.store.vocabulary().await?);
            print!("{text}");
        }
        VocabAction::Remove { heard } => {
            let removed = hub.store.remove_vocabulary(heard.trim()).await?;
            println!("{}", vocab_remove_text(heard.trim(), removed));
        }
    }
    Ok(())
}

/// `letopis preview`: what the user would see, read from the database as it
/// is with no model calls and nothing written. Exits 1 when a picking path
/// attempted a model call — a bug the user must hear about.
#[allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI prints its results on stdout and its errors on stderr; that is its job"
)]
pub(super) async fn preview(
    config: &str,
    what: PreviewArg,
    at: String,
    confirm_db: String,
) -> anyhow::Result<()> {
    use letopis_hub::preview::PreviewWhat;
    let sections: Vec<PreviewWhat> = match what {
        PreviewArg::Review => vec![PreviewWhat::Review],
        PreviewArg::Morning => vec![PreviewWhat::Morning],
        PreviewArg::Cards => vec![PreviewWhat::Cards],
        PreviewArg::Pages => vec![PreviewWhat::Pages],
        PreviewArg::All => PreviewWhat::ALL.to_vec(),
    };
    let report = letopis_hub::preview::run(config, &sections, &at, &confirm_db).await?;
    print!("{}", report.text);
    // A picking path that needs a model is a bug the user must hear about.
    if report.model_calls > 0 {
        eprintln!(
            "error: the preview attempted {} model call(s); a picking path must not need a model",
            report.model_calls
        );
        std::process::exit(1);
    }
    Ok(())
}
