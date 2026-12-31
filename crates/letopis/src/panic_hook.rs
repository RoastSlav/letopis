//! The hub's panic hook: one line per panic — the thread and the place — and never the
//! panic message, which can quote the user's text.

use std::io::Write;

/// One panic line: the thread and the place, never the payload.
pub(crate) fn panic_line(thread: &str, file: &str, line: u32) -> String {
    format!("panic in {thread} at {file}:{line}")
}

/// Writes one panic line where it will be seen: through tracing when this target's error
/// level is enabled, and on `stderr` when the filter would drop it — a panic must never
/// print nothing (r1).
fn report(line: &str, mut stderr: impl Write) {
    if tracing::enabled!(tracing::Level::ERROR) {
        tracing::error!("{line}");
    } else {
        let _ = writeln!(stderr, "{line}");
    }
}

/// Installs the hook: every panic writes one line and unwinds as usual. The subscriber
/// must already be set; `main` installs this right after `.init()`.
pub(crate) fn install() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let (file, line) = match info.location() {
            Some(location) => (location.file(), location.line()),
            None => ("<unknown>", 0),
        };
        report(&panic_line(name, file, line), std::io::stderr());
    }));
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::{panic_line, report};

    /// A buffer that collects what it is given.
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The bytes a buffer holds, as text.
    fn text(buffer: &Buffer) -> String {
        let written = buffer.0.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&written).to_string()
    }

    /// The line names the thread and the place, and takes no payload at all.
    #[test]
    fn the_line_names_the_thread_and_the_place() {
        assert_eq!(
            panic_line("tokio-runtime", "src/main.rs", 42),
            "panic in tokio-runtime at src/main.rs:42"
        );
    }

    /// The choice: a filter naming this target gets the line through tracing, and a
    /// filter naming only other targets gets it on stderr, so nothing is lost.
    #[test]
    fn the_line_goes_where_the_filter_will_show_it() {
        let line = "panic in worker at src/main.rs:7";
        let tracing_buffer = Buffer::default();
        let writer = tracing_buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("letopis=debug"))
            .with_writer(move || writer.clone())
            .finish();
        let mut stderr = Buffer::default();
        tracing::subscriber::with_default(subscriber, || report(line, &mut stderr));
        assert!(
            text(&tracing_buffer).contains(line),
            "a filter naming this target shows it in tracing: {:?}",
            text(&tracing_buffer)
        );
        assert!(
            text(&stderr).is_empty(),
            "tracing takes it, so stderr stays quiet: {:?}",
            text(&stderr)
        );

        let tracing_buffer = Buffer::default();
        let writer = tracing_buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("letopis_hub=debug"))
            .with_writer(move || writer.clone())
            .finish();
        let mut stderr = Buffer::default();
        tracing::subscriber::with_default(subscriber, || report(line, &mut stderr));
        assert!(
            !text(&tracing_buffer).contains(line),
            "a filter naming only other targets drops it from tracing: {:?}",
            text(&tracing_buffer)
        );
        assert!(
            text(&stderr).contains(line),
            "the same line goes to stderr instead: {:?}",
            text(&stderr)
        );
    }
}
