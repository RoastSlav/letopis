//! Manifest parsing and validation.
#![allow(clippy::expect_used, clippy::panic)]

use letopis_plugin_sdk::{Manifest, ManifestError};

const ECHO: &str = include_str!("../echo/plugin.toml");

fn with(from: &str, to: &str) -> String {
    assert!(ECHO.contains(from), "fixture lacks {from}");
    ECHO.replacen(from, to, 1)
}

fn invalid_path(text: &str) -> String {
    match Manifest::parse(text) {
        Err(ManifestError::Invalid { path, .. }) => path,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn the_echo_manifest_parses() {
    let m = Manifest::parse(ECHO).expect("parses");
    assert_eq!(m.name, "echo");
    assert_eq!(m.jobs[0].every_minutes, 15);
    assert_eq!(m.tools.len(), 2);
    assert_eq!(m.tools[0].params["text"], "What to echo");
    assert_eq!(m.commands[0].name, "hello");
    assert_eq!(m.secrets, ["echo_token"]);
    assert!(!m.sensitive);
}

#[test]
fn bad_name_secret_interval_and_protocol_carry_the_path() {
    assert_eq!(
        invalid_path(&with("name = \"echo\"", "name = \"Finance\"")),
        "name"
    );
    assert_eq!(
        invalid_path(&with("\"echo_token\"", "\"Bad-Name\"")),
        "secrets[0]"
    );
    assert_eq!(
        invalid_path(&with("every_minutes = 15", "every_minutes = 5")),
        "jobs[0].every_minutes"
    );
    assert_eq!(
        invalid_path(&with("protocol = 1", "protocol = 2")),
        "protocol"
    );
}

#[test]
fn an_unknown_key_is_a_parse_error_naming_it() {
    match Manifest::parse(&format!("{ECHO}\nsurprise = 1\n")) {
        Err(ManifestError::Parse(m)) => assert!(m.contains("surprise"), "{m}"),
        other => panic!("expected Parse, got {other:?}"),
    }
}

#[test]
fn names_follow_the_charset_and_length() {
    for bad in ["a/b", "a..b", "-echo", "_echo", &"a".repeat(41)] {
        assert_eq!(
            invalid_path(&with("name = \"echo\"", &format!("name = \"{bad}\""))),
            "name",
            "{bad}"
        );
    }
    assert_eq!(
        invalid_path(&with("\"echo_token\"", "\"_tok\"")),
        "secrets[0]"
    );
    assert_eq!(
        invalid_path(&with("name = \"capture\"", "name = \"../x\"")),
        "jobs[0].name"
    );
    assert_eq!(
        invalid_path(&with("name = \"say\"", "name = \"say/it\"")),
        "tools[0].name"
    );
    assert_eq!(
        invalid_path(&with("name = \"hello\"", "name = \"-hi\"")),
        "commands[0].name"
    );
}

#[test]
fn duplicates_are_refused_with_the_second_path() {
    assert_eq!(
        invalid_path(&with(
            "secrets = [\"echo_token\"]",
            "secrets = [\"a\", \"a\"]"
        )),
        "secrets[1]"
    );
    assert_eq!(
        invalid_path(&format!(
            "{ECHO}\n[[jobs]]\nname = \"capture\"\nevery_minutes = 20\ndescription = \"d\"\n"
        )),
        "jobs[1].name"
    );
    assert_eq!(
        invalid_path(&with("name = \"slow\"", "name = \"say\"")),
        "tools[1].name"
    );
    assert_eq!(
        invalid_path(&format!(
            "{ECHO}\n[[commands]]\nname = \"hello\"\nusage = \"u\"\ndescription = \"d\"\n"
        )),
        "commands[1].name"
    );
}
