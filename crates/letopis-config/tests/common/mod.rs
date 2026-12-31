//! The shared fixtures for the config integration tests: one minimal valid config
//! and the empty environment override map.

// The harness is compiled into every integration test binary; a given binary may use only
// part of it, and that is not a bug worth a warning per binary.
#![allow(dead_code)]

use std::collections::BTreeMap;

/// A minimal config: one provider, every role on it.
pub const BASE: &str = r#"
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
"#;

/// No environment overrides.
pub fn env() -> BTreeMap<String, String> {
    BTreeMap::new()
}
