//! Every line the desk helper prints, in one module. The binary has no logging
//! framework: its output is the interface, so the print lints are allowed here and
//! only here. The report lines are built by the flows as plain strings, so tests can
//! check them without spawning the binary.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the desk helper is a CLI binary; printing its results and errors is its whole interface"
)]

/// One line on stdout.
pub fn line(text: &str) {
    println!("{text}");
}

/// One line on stderr.
pub fn err_line(text: &str) {
    eprintln!("{text}");
}
