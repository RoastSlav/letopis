//! The optional `rerank` role chain: unset means no reranker — searches
//! keep their store order and no boosts are applied; set, its names must be known
//! providers like any other role's.

mod common;

use common::env;
use letopis_config::load_str;

/// The config with one provider `qwen` and the `[roles]` block as given.
fn config_with(roles_block: &str) -> String {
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
base_url = "http://127.0.0.1:9/v1"
model = "m"
local = true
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
{roles_block}

[schedule]
morning = "08:30"
evening_review = "19:00"
"#
    )
}

/// The rerank chain is optional: no key at all means no reranker, an empty list.
#[test]
fn rerank_unset_is_empty() {
    let config = load_str(&config_with(""), &env()).unwrap();
    assert!(config.roles.rerank.is_empty());
}

/// A set chain loads like any other role's.
#[test]
fn rerank_set_loads() {
    let config = load_str(&config_with("rerank = [\"qwen\"]"), &env()).unwrap();
    assert_eq!(config.roles.rerank, vec!["qwen".to_string()]);
}

/// A set chain names known providers only — an unknown one is refused with its path.
#[test]
fn rerank_unknown_provider_is_refused() {
    let err = load_str(&config_with("rerank = [\"ghost\"]"), &env()).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("roles.rerank[0]"),
        "the error names the path, got: {message}"
    );
}
