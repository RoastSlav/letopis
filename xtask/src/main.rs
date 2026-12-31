//! Developer tasks.
//!
//! - `cargo xtask arch-check`: check the crate dependency rules (ARCHITECTURE.md R1, R4)
//!   the R7 file-size rule and the documentation links.
//! - `cargo xtask dist`: build the release archives into `target/dist`.
//! - `cargo xtask ci`: fmt, clippy, tests and arch-check, the same gates CI runs.

mod arch;
mod ci;
mod dist;
mod docs;
mod lines;
mod sweep;

use anyhow::Context;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Check the crate dependency rules and the file-size rule.
    ArchCheck,
    /// Run every gate.
    Ci,
    /// Build the release archives and their checksums into `target/dist`.
    Dist,
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().task {
        Task::ArchCheck => arch_check(),
        Task::Ci => ci::run(),
        Task::Dist => dist::run(),
    }
}

#[allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "xtask's output is its job: progress on stdout, violations on stderr"
)]
fn arch_check() -> anyhow::Result<()> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .exec()
        .context("running cargo metadata")?;
    let crates = arch::from_metadata(&metadata)?;
    let mut violations = arch::check(&crates);
    violations.extend(lines::file_size_violations(std::path::Path::new(
        metadata.workspace_root.as_str(),
    ))?);
    violations.extend(docs::violations(std::path::Path::new(
        metadata.workspace_root.as_str(),
    ))?);
    if violations.is_empty() {
        println!("arch-check: {} crates, no violations", crates.len());
        return Ok(());
    }
    eprintln!("arch-check: {} violation(s):", violations.len());
    for violation in &violations {
        eprintln!("  {violation}");
    }
    anyhow::bail!("arch-check failed")
}
