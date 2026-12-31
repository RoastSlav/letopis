//! The per-provider `trusted` flag: its defaults and its independence from the host rule.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use common::{BASE, env};
use letopis_config::{Provider, load_str};

/// The base config with its provider table replaced by `table`.
fn with_provider(table: &str) -> String {
    let start = BASE.find("[providers.qwen]").expect("provider table");
    let end = BASE[start..].find("[vault]").expect("vault table") + start;
    format!("{}{}\n{}", &BASE[..start], table, &BASE[end..])
}

/// The `trusted` value of the `qwen` provider in the config built from `table`.
fn trusted(table: &str) -> bool {
    let config = load_str(&with_provider(table), &env()).expect("loads");
    match config.providers.get("qwen").expect("qwen") {
        Provider::OpenAi { trusted, .. } | Provider::Codex { trusted, .. } => *trusted,
    }
}

const OPENAI: &str = "[providers.qwen]\nkind = \"openai\"\nmodel = \"m\"\nvision = true\n";

#[test]
fn a_local_openai_provider_is_trusted_by_default() {
    let t = format!("{OPENAI}base_url = \"http://127.0.0.1:9/v1\"\nlocal = true\n");
    assert!(trusted(&t));
}

#[test]
fn a_cloud_openai_provider_is_untrusted_by_default() {
    let t = format!("{OPENAI}base_url = \"https://openrouter.ai/api/v1\"\n");
    assert!(!trusted(&t));
}

#[test]
fn trusted_true_works_on_a_cloud_provider() {
    let t = format!("{OPENAI}base_url = \"https://openrouter.ai/api/v1\"\ntrusted = true\n");
    assert!(trusted(&t));
}

#[test]
fn a_local_provider_may_be_marked_untrusted() {
    let t =
        format!("{OPENAI}base_url = \"http://127.0.0.1:9/v1\"\nlocal = true\ntrusted = false\n");
    assert!(!trusted(&t));
}

#[test]
fn codex_is_untrusted_by_default_and_trusted_on_request() {
    let base = "[providers.qwen]\nkind = \"codex\"\nbinary = \"codex\"\n";
    assert!(!trusted(base));
    assert!(trusted(&format!("{base}trusted = true\n")));
}

#[test]
fn an_unknown_provider_key_is_still_refused() {
    let t = format!("{OPENAI}base_url = \"http://127.0.0.1:9/v1\"\ntrustd = true\n");
    assert!(load_str(&with_provider(&t), &env()).is_err());
}
