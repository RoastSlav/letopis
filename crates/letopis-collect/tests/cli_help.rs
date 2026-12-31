//! `--help` and `--version` succeed and print on stdout.

#![allow(
    clippy::expect_used,
    reason = "test code fails loudly on broken preconditions"
)]

use std::process::Command;

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code"
)]
fn help_and_version_exit_zero_on_stdout() {
    for flag in ["--help", "--version"] {
        let out = Command::new(env!("CARGO_BIN_EXE_letopis-collect"))
            .arg(flag)
            .output()
            .expect("run the binary");
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        assert!(!out.stdout.is_empty() && out.stderr.is_empty(), "{flag}");
    }
}
