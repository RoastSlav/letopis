//! The deprecation warning for the old `[schedule] tidy` key.
//!
//! This is the only test in this binary on purpose. Capturing a `tracing` event is not
//! safe to run alongside other tests that emit tracing events in the same process: with
//! the sibling tests in `dreaming.rs` (which load configs that fire bare warns), this
//! capture intermittently came back empty. Run alone, it is stable.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use jiff::civil::Time;
use letopis_config::load_str;

/// A minimal config with the old `[schedule] tidy` key and no `[dreaming]` section.
const OLD_CONFIG: &str = r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "postgres://letopis@db/letopis"

[discord]
token = "tok"
owner_id = 42

[providers.qwen]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
vision = true

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["qwen"]
check = ["qwen"]
chat = ["qwen"]
vision = ["qwen"]
tidy = ["qwen"]

[schedule]
morning = "08:30"
evening_review = "19:00"
tidy = "04:00"
"#;

/// A buffer that collects what a logging subscriber writes to it.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // A poisoned lock still holds the bytes written before the panic.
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

/// The old key still parses: it becomes the quiet start, and the load warns that the
/// key is deprecated and says where the quiet start lives now.
#[test]
fn the_old_tidy_key_warns_and_falls_back_to_quiet_start() {
    let buffer = Buffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let config = load_str(OLD_CONFIG, &BTreeMap::new()).unwrap();
        assert_eq!(config.dreaming.quiet_start, Time::new(4, 0, 0, 0).unwrap());
        assert_eq!(config.dreaming.quiet_end, Time::new(6, 0, 0, 0).unwrap());
    });
    let logs = String::from_utf8_lossy(&buffer.0.lock().unwrap_or_else(|e| e.into_inner()))
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert!(
        logs.iter()
            .any(|line| line.contains("deprecated") && line.contains("quiet_start")),
        "the load warns about the old key: {logs:?}"
    );
}
