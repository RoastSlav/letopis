//! The trust lines of `/status`: a role whose chain has no trusted provider is flagged.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code fails loudly on broken preconditions"
)]

use letopis_config::load_str;
use letopis_core::ports::StatusSource;
use letopis_hub::settings_status::TrustStatus;
use std::collections::BTreeMap;

fn config(extra_roles: &str) -> letopis_config::Config {
    letopis_hub::install_tls_provider();
    let text = format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "/data"

[database]
url = "postgres://letopis@db/letopis"

[discord]
token = "tok"
owner_id = 42

[providers.local]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
local = true
vision = true

[providers.codex]
kind = "codex"
binary = "codex"

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["local"]
check = ["local"]
chat = ["codex"]
vision = ["local"]
tidy = ["local"]
{extra_roles}

[schedule]
morning = "08:30"
evening_review = "19:00"
"#
    );
    load_str(&text, &BTreeMap::new()).unwrap()
}

#[tokio::test]
async fn only_the_role_without_a_trusted_model_is_flagged() {
    let lines = TrustStatus::from_config(&config(""))
        .unwrap()
        .status_lines()
        .await;
    assert_eq!(
        lines,
        vec!["⚠ chat: no trusted model — sensitive items can't use it"]
    );
}

#[tokio::test]
async fn a_trusted_provider_in_the_chain_clears_the_warning_and_the_grader_is_skipped() {
    let lines = TrustStatus::from_config(&config("grader = [\"codex\"]"))
        .unwrap()
        .status_lines()
        .await;
    // Grader (untrusted codex) is not flagged; chat still is.
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("chat"), "{lines:?}");
}
