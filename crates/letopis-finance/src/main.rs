//! The `letopis-finance` plugin binary: serves the plugin protocol on stdio.
//! Stdout is the protocol; this process logs through the host handle or to stderr only.

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use letopis_finance::{FinancePlugin, SystemClock};
use letopis_plugin_sdk::serve_stdio;

/// Installs ring as the process's rustls crypto provider (reqwest is built with
/// `rustls-no-provider`, R10). Same helper as `letopis-llm/src/tls.rs`.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
fn install_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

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
    install_ring_provider();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    let result = rt.block_on(serve_stdio(FinancePlugin::new(Arc::new(SystemClock))));
    // Stdin is read on a blocking thread; do not wait for it.
    rt.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::panic_line;

    /// The line names the thread and the place, and takes no payload at all.
    #[test]
    fn the_line_names_the_thread_and_the_place() {
        assert_eq!(
            panic_line("main", "src/main.rs", 1),
            "panic in main at src/main.rs:1"
        );
    }
}
