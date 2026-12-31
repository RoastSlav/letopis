//! The binary's clap exits: `--help` and `--version` leave 0 on stdout, as clap exits
//! them — not 1 on stderr.

use std::process::{Command, Output};

/// Runs the binary with one argument and its output.
#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
#[allow(
    clippy::expect_used,
    reason = "the test binary must exist for the test to mean anything"
)]
fn run(arg: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_letopis-desk"))
        .arg(arg)
        .output()
        .expect("the binary runs")
}

#[test]
fn help_exits_zero_on_stdout() {
    let output = run("--help");
    assert!(output.status.success(), "exit 0: {:?}", output.status);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.contains("letopis-desk"), "{text}");
    assert!(text.contains("ptt"), "{text}");
    assert!(output.stderr.is_empty(), "nothing on stderr");
}

#[test]
fn version_exits_zero_on_stdout() {
    let output = run("--version");
    assert!(output.status.success(), "exit 0: {:?}", output.status);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.contains("letopis-desk"), "{text}");
    assert!(output.stderr.is_empty(), "nothing on stderr");
}
