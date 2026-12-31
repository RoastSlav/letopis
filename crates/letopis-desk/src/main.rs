//! The `letopis-desk` binary: parses the CLI, wires the real seams, runs one command
//! and prints its outcome. Thin on purpose — all logic is in the lib, and every
//! printed line goes through the output module. `main` returns an [`ExitCode`];
//! nothing panics.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use letopis_desk::{cli, notify, output, proc, spawn, tls};

/// The panic hook: one line per panic on stderr — the thread and the place, never the
/// payload, which can quote the user's text. A closed stderr is ignored, not a
/// panic of its own. Unwinding and the exit code stay.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let (file, line) = match info.location() {
            Some(location) => (location.file(), location.line()),
            None => ("<unknown>", 0),
        };
        let _ = writeln!(std::io::stderr(), "{}", panic_line(name, file, line));
    }));
}

/// One panic line: the thread and the place, never the payload.
fn panic_line(thread: &str, file: &str, line: u32) -> String {
    format!("panic in {thread} at {file}:{line}")
}

fn main() -> ExitCode {
    install_panic_hook();
    let cli = match cli::Cli::try_parse() {
        Ok(cli) => cli,
        // clap's own exit: --help and --version leave 0 on stdout; a usage error is
        // clap's exit code, not this binary's.
        Err(error) => error.exit(),
    };
    // reqwest is built without a crypto provider (R10): install ring before any
    // client is built.
    tls::ring_provider();
    let Some(home_var) = std::env::var_os("HOME") else {
        output::err_line("HOME is not set");
        return ExitCode::FAILURE;
    };
    let home = PathBuf::from(home_var);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => {
            output::err_line("cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    // The notifier is real and ungated here: the flows gate it by `[ptt] notify`.
    let notifier = notify::DesktopNotifier::new(&spawn::System);
    let deps = cli::Deps {
        spawner: &spawn::System,
        proc: &proc::RealProcfs,
        notifier: &notifier,
        home: &home,
        xdg_runtime: std::env::var_os("XDG_RUNTIME_DIR"),
        xdg_state: std::env::var_os("XDG_STATE_HOME"),
    };
    let outcome = rt.block_on(cli::run(&cli, &deps));
    for line in &outcome.out {
        output::line(line);
    }
    for line in &outcome.err {
        output::err_line(line);
    }
    outcome.exit
}

#[cfg(test)]
mod tests {
    use super::panic_line;

    /// The line names the thread and the place, and takes no payload at all.
    #[test]
    fn the_line_names_the_thread_and_the_place() {
        assert_eq!(
            panic_line("ptt", "src/main.rs", 7),
            "panic in ptt at src/main.rs:7"
        );
    }
}
