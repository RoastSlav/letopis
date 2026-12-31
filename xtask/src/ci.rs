//! `cargo xtask ci`: run every gate in order and stop at the first failure. The test
//! gate is wrapped in the leftover-database sweep: once before it and once
//! after it, whether the tests passed or failed; skipped when `LETOPIS_TEST_DATABASE_URL`
//! is unset. The browser gate runs only when `LETOPIS_BROWSER_TESTS` is `1`, and
//! removes `browser/test-results` after a passing run.

use anyhow::Context;
use std::process::{Command, ExitStatus};

use crate::sweep;

/// The gates CI runs, in order: the gate's name and its argv — one argv per gate;
/// the browser gate's build and cleanup are the gate's own steps in [`run`].
const GATES: &[(&str, &[&str])] = &[
    ("fmt", &["cargo", "fmt", "--all", "--", "--check"]),
    (
        "clippy",
        &[
            "cargo",
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    ),
    ("test", &["cargo", "test", "--workspace"]),
    ("arch-check", &["cargo", "xtask", "arch-check"]),
    ("browser", &["npm", "--prefix", "browser", "test"]),
    (
        "hermes-plugin",
        &[
            "python3",
            "-B",
            "-m",
            "unittest",
            "discover",
            "-s",
            "integrations/hermes/tests",
            "-t",
            "integrations/hermes",
        ],
    ),
];

/// The example the browser gate builds before running the tests: the server
/// every browser test spawns. Built, never installed: the gate fails
/// when `browser/node_modules` is missing and names the command to run.
const BROWSER_SERVER_BUILD: &[&str] = &[
    "cargo",
    "build",
    "-p",
    "letopis-web",
    "--example",
    "browser_server",
];

/// Run every gate in order, printing each step; stop at the first failure. The sweeps
/// around the test gate run whatever the gate's outcome.
#[allow(
    clippy::print_stdout,
    reason = "xtask prints its progress; that is the job of the ci task"
)]
pub fn run() -> anyhow::Result<()> {
    let server_url = std::env::var("LETOPIS_TEST_DATABASE_URL").ok();
    for (name, argv) in GATES {
        sweep_around_test_gate("before the tests", name, &server_url)?;
        println!("== {name}");
        if *name == "hermes-plugin" && !on_path("python3") {
            println!("python3 is not on PATH; skipping the hermes-plugin gate");
            continue;
        }
        if *name == "browser" {
            if !browser_gate_runs(std::env::var("LETOPIS_BROWSER_TESTS").ok().as_deref()) {
                println!("LETOPIS_BROWSER_TESTS is not 1; skipping the browser gate");
                continue;
            }
            if !std::path::Path::new("browser/node_modules").is_dir() {
                anyhow::bail!(
                    "browser/node_modules is missing; run `npm --prefix browser ci` first"
                );
            }
            let built = run_gate(BROWSER_SERVER_BUILD)?;
            if !built.success() {
                anyhow::bail!("browser failed: building the browser_server example");
            }
        }
        let passed = run_gate(argv)?.success();
        sweep_around_test_gate("after the tests", name, &server_url)?;
        if *name == "browser" && passed {
            drop_test_results()?;
        }
        if !passed {
            anyhow::bail!("{name} failed");
        }
    }
    println!("all gates passed");
    Ok(())
}

/// Whether the browser gate runs: only when `LETOPIS_BROWSER_TESTS` is exactly
/// `1`. Set to anything else, or unset, skips it with one line.
fn browser_gate_runs(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Remove `browser/test-results` after a passing browser run: nothing a test
/// writes stays. A missing directory is fine — Playwright only creates
/// it when a test keeps output — any other failure fails CI.
fn drop_test_results() -> anyhow::Result<()> {
    match std::fs::remove_dir_all("browser/test-results") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(anyhow::Error::new(err).context("removing browser/test-results")),
    }
}

/// Drop leftover test databases around the test gate: a no-op unless
/// `name` is the test gate and `LETOPIS_TEST_DATABASE_URL` is set. Prints one line
/// with the count dropped; a failed drop fails CI with the name and the error.
#[allow(
    clippy::print_stdout,
    reason = "the sweep's count line is part of xtask's progress output"
)]
fn sweep_around_test_gate(
    phase: &str,
    name: &str,
    server_url: &Option<String>,
) -> anyhow::Result<()> {
    if name != "test" {
        return Ok(());
    }
    let Some(url) = server_url.as_ref() else {
        return Ok(());
    };
    let dropped =
        sweep::sweep(url).with_context(|| format!("sweeping leftover test databases {phase}"))?;
    println!("sweep {phase}: dropped {dropped} leftover database(s)");
    Ok(())
}

/// Whether an executable of this name sits in a `PATH` directory.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

#[allow(
    clippy::disallowed_methods,
    reason = "xtask may spawn processes (ARCHITECTURE.md R3): the ci task runs cargo itself"
)]
fn run_gate(argv: &[&str]) -> anyhow::Result<ExitStatus> {
    let (program, args) = argv.split_first().context("empty command")?;
    Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("running {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermes_plugin_gate_runs_last_and_python_lookup_finds_nothing_for_junk() {
        assert_eq!(GATES.last().map(|(name, _)| *name), Some("hermes-plugin"));
        assert!(!on_path("no-such-program-letopis"));
    }

    /// Every gate holds exactly one argv: the browser gate's build
    /// and cleanup are its own steps in `run`, never a second argv in the list.
    #[test]
    fn every_gate_holds_one_argv() {
        for (name, argv) in GATES {
            assert!(!argv.is_empty(), "the {name} gate holds one argv");
        }
    }

    /// The browser gate's skip: only `LETOPIS_BROWSER_TESTS=1` runs
    /// it; any other value, set or unset, skips it.
    #[test]
    fn the_browser_gate_runs_only_when_its_variable_is_one() {
        assert!(browser_gate_runs(Some("1")));
        assert!(!browser_gate_runs(Some("0")));
        assert!(!browser_gate_runs(Some("true")));
        assert!(!browser_gate_runs(Some("")));
        assert!(!browser_gate_runs(None));
    }

    /// The browser gate's argv: the npm tests of `browser/`, run
    /// after the gate builds the example.
    #[test]
    fn the_browser_gate_argv_runs_the_npm_tests() {
        let (_, argv) = GATES
            .iter()
            .find(|(name, _)| *name == "browser")
            .expect("the browser gate is in the list");
        assert_eq!(*argv, ["npm", "--prefix", "browser", "test"]);
    }

    /// The browser gate's build argv: exactly the
    /// example build the fixture spawns, nothing more.
    #[test]
    fn the_browser_gate_builds_the_example_server() {
        assert_eq!(
            BROWSER_SERVER_BUILD,
            [
                "cargo",
                "build",
                "-p",
                "letopis-web",
                "--example",
                "browser_server"
            ]
        );
    }
}
