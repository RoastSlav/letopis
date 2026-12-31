//! The `local = true` host check: a cloud provider marked local
//! would price every call as free, so its base URL's host must be loopback, a private
//! range, a `.local` name or a single label.

mod common;

use common::env;
use letopis_config::{Provider, load_str};

/// The config with one provider at `base_url`, `local` as given.
fn config_with(base_url: &str, local: bool) -> String {
    format!(
        r#"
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
base_url = "{base_url}"
model = "m"
local = {local}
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
"#
    )
}

/// Loopback, private-range, `.local` and single-label hosts are all fine for a
/// provider marked local.
#[test]
fn a_local_provider_may_have_a_local_host() {
    for base_url in [
        "http://127.0.0.1:9/v1",
        "http://192.168.50.238:8080/v1",
        "http://nas.local:8080/v1",
        "http://myserver:8080/v1",
    ] {
        let config = load_str(&config_with(base_url, true), &env());
        assert!(
            config.is_ok(),
            "{base_url} should be accepted: {:?}",
            config.err().map(|e| e.to_string())
        );
    }
}

/// A cloud provider marked local is refused, naming the key.
#[test]
fn a_cloud_provider_marked_local_is_refused() {
    let err = load_str(&config_with("https://openrouter.ai/api/v1", true), &env()).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("providers.qwen.base_url"), "{message}");
    assert!(message.contains("local = true"), "{message}");
}

/// The Tailscale CGNAT range 100.64.0.0/10 and `.ts.net` names are
/// local hosts — the user may run a local model on the tailnet.
#[test]
fn a_local_provider_may_have_a_tailscale_host() {
    for base_url in [
        "http://100.64.0.1:8080/v1",
        "http://100.127.255.254:8080/v1",
        "http://my-machine.ts.net:8080/v1",
    ] {
        let config = load_str(&config_with(base_url, true), &env());
        assert!(
            config.is_ok(),
            "{base_url} should be accepted: {:?}",
            config.err().map(|e| e.to_string())
        );
    }
}

/// Addresses just outside 100.64.0.0/10 and look-alike names are not
/// local hosts, so `local = true` stays refused for them.
#[test]
fn tailscale_lookalikes_are_not_local() {
    for base_url in [
        "http://100.63.255.255:8080/v1", // one below the range
        "http://100.128.0.1:8080/v1",    // one above the range
        "http://100.64.0.1.evil.com:8080/v1",
        "http://not-ts.net:8080/v1",
    ] {
        let err = load_str(&config_with(base_url, true), &env()).unwrap_err();
        assert!(
            err.to_string().contains("providers.qwen.base_url"),
            "{base_url} should be refused: {err}"
        );
    }
}

/// Without `local = true` a public host is fine (the ordinary cloud setup).
#[test]
fn a_cloud_provider_without_local_is_fine() {
    let config = load_str(&config_with("https://openrouter.ai/api/v1", false), &env());
    assert!(config.is_ok(), "{:?}", config.err().map(|e| e.to_string()));
}

/// A Codex provider may leave `binary` out; it is then `codex`, as the guides say.
#[test]
fn a_codex_provider_defaults_its_binary() {
    let text = config_with("http://127.0.0.1:9/v1", true)
        .replace("[vault]", "[providers.codex]\nkind = \"codex\"\n\n[vault]");
    let config = load_str(&text, &env()).expect("loads without a binary");
    assert!(matches!(
        &config.providers["codex"],
        Provider::Codex { binary, .. } if binary == "codex"
    ));
}
