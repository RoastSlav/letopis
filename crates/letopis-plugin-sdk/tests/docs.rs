//! `docs/plugins.md` stays in step with the protocol and the echo manifest.
#![allow(clippy::expect_used)]

use letopis_plugin_sdk::Manifest;
use letopis_plugin_sdk::protocol::{
    METHOD_CAPTURE_ADD, METHOD_COMMAND_RUN, METHOD_INITIALIZE, METHOD_JOB_RUN, METHOD_LOG,
    METHOD_NOTIFY, METHOD_SHUTDOWN, METHOD_TOOL_CALL,
};

const DOC: &str = include_str!("../../../docs/plugins.md");
const ECHO: &str = include_str!("../echo/plugin.toml");

fn toml_block() -> &'static str {
    let start = DOC.find("```toml\n").expect("a toml block") + "```toml\n".len();
    let end = start + DOC[start..].find("```").expect("the block closes");
    &DOC[start..end]
}

#[test]
fn the_doc_example_parses_and_is_the_echo_manifest() {
    let m = Manifest::parse(toml_block()).expect("the example parses");
    assert_eq!(m.name, "echo");
    assert_eq!(toml_block().trim(), ECHO.trim());
}

#[test]
fn the_doc_names_every_method() {
    for method in [
        METHOD_INITIALIZE,
        METHOD_JOB_RUN,
        METHOD_TOOL_CALL,
        METHOD_COMMAND_RUN,
        METHOD_SHUTDOWN,
        METHOD_CAPTURE_ADD,
        METHOD_NOTIFY,
        METHOD_LOG,
    ] {
        assert!(DOC.contains(&format!("`{method}")), "doc lacks {method}");
    }
}
