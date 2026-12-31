//! The desk README: its config example parses with the real config parser, and it
//! names the binds, the client scope and the resend section.

#![allow(
    clippy::expect_used,
    reason = "the README test reads its own fixture text; a missing fence or block is a test bug, not a runtime error"
)]

use std::path::Path;

use letopis_desk::config;

/// The README text.
const README: &str = include_str!("../../../integrations/desk/README.md");

/// The fenced `toml` block of the README, as written.
fn toml_block() -> &'static str {
    let start = README
        .find("```toml\n")
        .expect("the config example is fenced")
        + "```toml\n".len();
    let end = README[start..].find("\n```").expect("the block closes");
    &README[start..start + end]
}

#[test]
fn readme_config_example_parses() {
    let config = config::from_str(toml_block(), Path::new("/home/owner"))
        .expect("the config example parses");
    assert_eq!(config.hub, "https://letopis.example.com");
    // The example leaves `ca_cert` commented out — it is only for a private
    // certificate; the `[ptt]` keys are the defaults' numbers.
    assert_eq!(config.ca_cert, None);
    assert_eq!(config.ptt.min_seconds, 0.5);
    assert_eq!(config.ptt.max_seconds, 300.0);
    assert!(config.ptt.notify);
}

#[test]
fn readme_names_the_binds() {
    for text in [
        "letopis-desk ptt start",
        "bindr",
        "letopis-desk ptt stop",
        "--scope voice",
        "When sending failed",
        "letopis-desk ptt resend",
    ] {
        assert!(README.contains(text), "the README must name {text}");
    }
}
