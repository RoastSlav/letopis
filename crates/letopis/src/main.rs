//! The Letopis binary: `serve`, `migrate`, `capture`, `captures`, `ask`, `eval`,
//! `status`, `sim`, `preview`, `undo`, `evidence`, `vocab`,
//! `client`, `settings`, `secret`, `plugin`, `web`.
//! The composition root (rule R5): it builds the hub through `letopis_hub` and
//! runs the real engine services through it.

mod captures_cmd;
mod client_cmd;
mod dispatch;
mod panic_hook;
mod passive_cmd;
mod plugin_cmd;
mod secret_cmd;
mod settings_cmd;
mod trust_cmd;
mod web_cmd;

use clap::{Parser, Subcommand};

/// Letopis: a self-hosted personal assistant and second brain.
#[derive(Debug, Parser)]
#[command(name = "letopis", version)]
struct Cli {
    /// Path to the configuration file.
    #[arg(long, short, env = "LETOPIS_CONFIG", default_value = "letopis.toml")]
    config: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the hub: chat bot, job worker, scheduler.
    Serve,
    /// Apply database migrations.
    Migrate,
    /// Save one capture from the command line.
    Capture {
        /// The text.
        text: String,
        /// Run the check step inline once filing is done, and print what it changed
        /// and its question. The queued check job then finds the capture already
        /// checked and does nothing.
        #[arg(long)]
        follow: bool,
    },
    /// The saved messages that were never processed: list them, or with
    /// `--queue` queue their jobs.
    Captures {
        /// What to do.
        #[command(subcommand)]
        action: captures_cmd::CapturesAction,
    },
    /// Ask a question.
    Ask {
        /// The question.
        question: String,
        /// Print the answer's trace — the prompt as sent, the tool calls with
        /// their results, whether the answer was forced — before the answer.
        #[arg(long)]
        show_context: bool,
    },
    /// Show model reachability, counts and recent background runs.
    Status,
    /// Read and change the settings stored in the database.
    Settings {
        #[command(subcommand)]
        action: settings_cmd::SettingsAction,
    },
    /// Let a model receive sensitive personal data (health, money, identity). Asks for
    /// `--yes`; nothing is written without it.
    Trust {
        /// The provider's name, as in `[providers.<name>]`.
        provider: String,
        /// Confirm: the provider may then receive sensitive personal data.
        #[arg(long)]
        yes: bool,
    },
    /// Stop sending sensitive personal data to a model.
    Untrust {
        /// The provider's name.
        provider: String,
    },
    /// Create the master key and store, list and remove secrets.
    Secret {
        #[command(subcommand)]
        action: secret_cmd::SecretAction,
    },
    /// Manage plugins: list them, approve what is on disk, enable and disable.
    Plugin {
        #[command(subcommand)]
        action: plugin_cmd::PluginAction,
    },
    /// Apply a reviewed plan as one logged, undoable run.
    Apply {
        /// Path to the plan JSON file.
        file: String,
        /// Show the plan's lines and write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Undo a run: list the latest runs, or undo one by its id.
    Undo {
        /// The run to undo: a full id, or a suffix of at least 6 characters of it. Without
        /// it, the latest 20 runs are listed, one per line.
        run: Option<String>,
    },
    /// Evidence links left behind by undos in early versions.
    #[command(hide = true)]
    Evidence {
        #[command(subcommand)]
        action: EvidenceAction,
    },
    /// Run the golden set through the quick pass and print the score table.
    /// Every case runs on a fresh scratch store; the real store is never touched.
    Eval {
        /// File every case with this model instead of the configured quick-pass model.
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
        /// Run the cases from this JSON file instead of the store's golden set.
        #[arg(long, value_name = "FILE")]
        cases: Option<String>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Exit 1 when the total is below this score (0–1).
        #[arg(long, value_name = "SCORE")]
        min: Option<f64>,
    },
    /// Play days of use on a copy: run a script with a moved clock, your
    /// messages, button presses and the scheduler's nights. Refuses to start unless
    /// `--confirm-db` names the database the config points at — never the live
    /// database by accident.
    #[command(hide = true)]
    Sim {
        /// Path to the script JSON.
        script: String,
        /// Where the event log goes: created, or appended to when it exists.
        #[arg(long)]
        log: String,
        /// The database name the script runs against; must match the config's.
        #[arg(long)]
        confirm_db: String,
        /// Run the real vault export: the sim skips it by default (its lanes carry
        /// a no-op that completes every export job at once). Implies
        /// `--quarter-steps`: the exports run at their quarter hours.
        #[arg(long)]
        export_vault: bool,
        /// Walk `until` in quarter hours instead of jumping to the next stop: the
        /// old, slower walk, kept for comparison.
        #[arg(long)]
        quarter_steps: bool,
    },
    /// Print what you would see — the evening review's cards, the morning, the
    /// proposal cards, tonight's page candidates — with no model calls and nothing
    /// written. Meant for a copy of the database: the clock is moved to `--at`, but
    /// the data is read as it is. Exits 1 when any model call was attempted.
    Preview {
        /// What to show.
        #[arg(value_enum)]
        what: PreviewArg,
        /// The local time to act as "now", like 2026-12-18T19:00 (the config's zone).
        #[arg(long)]
        at: String,
        /// The database name to read; must match the config's.
        #[arg(long)]
        confirm_db: String,
    },
    /// Show or forget the word fixes the quick pass learned.
    Vocab {
        /// What to do.
        #[command(subcommand)]
        action: VocabAction,
    },
    /// Manage the API clients: named callers of the HTTP API, each with its own token.
    Client {
        /// What to do.
        #[command(subcommand)]
        action: client_cmd::ClientAction,
    },
    /// Stats, forget and restore of the passive records the collector sends.
    Passive {
        /// What to do.
        #[command(subcommand)]
        action: passive_cmd::PassiveAction,
    },
    /// Set up and manage the web login.
    Web {
        #[command(subcommand)]
        action: web_cmd::WebAction,
    },
}

/// What `letopis vocab` can do.
#[derive(Debug, Subcommand)]
enum VocabAction {
    /// Print every word fix as `heard → right`, oldest first.
    List,
    /// Forget one word fix. Text it already rewrote is not changed back.
    Remove {
        /// The heard word of the fix to forget.
        heard: String,
    },
}

/// What `letopis evidence` can do.
#[derive(Debug, Subcommand)]
enum EvidenceAction {
    /// Show the leftover evidence links, one per line; remove them with `--yes` as one
    /// logged, undoable run. Nothing is written without it.
    Repair {
        /// Remove the links (one logged, undoable run).
        #[arg(long)]
        yes: bool,
        /// Print sensitive items' titles instead of `(sensitive item …)`.
        #[arg(long)]
        show_sensitive: bool,
    },
}

/// The sections `letopis preview` can show.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum PreviewArg {
    /// The evening review's cards and whether it would send.
    Review,
    /// The morning message.
    Morning,
    /// The proposal cards the next morning would offer.
    Cards,
    /// Tonight's page candidates.
    Pages,
    /// Every section, in that order.
    All,
}

#[tokio::main]
#[allow(
    clippy::print_stderr,
    reason = "the CLI reports its errors on stderr; that is the job of a command line"
)]
async fn main() {
    // reqwest needs a crypto provider before anything builds an HTTP client.
    letopis_hub::install_tls_provider();
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,letopis=debug".into()),
        )
        .init();
    // A panic logs the thread and the place, never its message.
    panic_hook::install();
    // The CLI reports errors as one readable line and exits 1, not a panic backtrace.
    if let Err(err) = dispatch::run(cli).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
