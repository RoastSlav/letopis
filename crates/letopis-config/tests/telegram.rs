//! The optional `[telegram]` section.

mod common;

use common::{BASE, env};
use letopis_config::{ConfigError, check_overlay, load_str};
use std::collections::BTreeMap;

/// A config with a `[telegram]` section holding `body`.
fn with_telegram(body: &str) -> String {
    format!("{BASE}\n[telegram]\n{body}\n")
}

/// 1. The section loads, the token resolves from its reference, and `Debug` hides it.
#[test]
fn a_telegram_section_loads() {
    let env = BTreeMap::from([("TG_TOKEN".to_string(), "123:abc".to_string())]);
    let config = load_str(
        &with_telegram("token = \"env:TG_TOKEN\"\nowner_id = 42"),
        &env,
    )
    .unwrap();
    let telegram = config.telegram.unwrap();
    assert_eq!(telegram.owner_id, 42);
    assert_eq!(telegram.token.expose(), "123:abc");
    assert!(!format!("{telegram:?}").contains("123:abc"));
    assert!(load_str(BASE, &env).unwrap().telegram.is_none());
}

/// 2. A zero owner id is refused at its path.
#[test]
fn a_zero_owner_id_is_refused() {
    let err = load_str(&with_telegram("token = \"tok\"\nowner_id = 0"), &env()).unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid { path, .. } if path == "telegram.owner_id"),
        "{err:?}"
    );
}

/// 3. The token is a secret field: a literal in the database overlay is refused, a reference
///    passes.
#[test]
fn a_literal_token_in_the_overlay_is_refused() {
    let literal: toml::Table = "[telegram]\ntoken = \"123:abc\"\n".parse().unwrap();
    let err = check_overlay(&literal).unwrap_err();
    assert!(matches!(&err, ConfigError::LiteralSecret { path } if path == "telegram.token"));
    let reference: toml::Table = "[telegram]\ntoken = \"secret:telegram_token\"\n"
        .parse()
        .unwrap();
    check_overlay(&reference).unwrap();
}

/// 4. `telegram` is a valid home with the section, in either order, and still refused without.
#[test]
fn telegram_is_a_home_only_with_its_section() {
    let section = "[telegram]\ntoken = \"tok\"\nowner_id = 42\n";
    let config = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"discord\", \"telegram\"]\n{section}"),
        &env(),
    )
    .unwrap();
    assert_eq!(config.channels.home, ["discord", "telegram"]);
    let err = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"telegram\"]\n"),
        &env(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.starts_with("channels.home"), "{err}");
}

/// 5. `LETOPIS_TELEGRAM_*` overrides reach the section.
#[test]
fn the_environment_can_override_the_owner_id() {
    let env = BTreeMap::from([("LETOPIS_TELEGRAM_OWNER_ID".to_string(), "77".to_string())]);
    let config = load_str(&with_telegram("token = \"tok\"\nowner_id = 42"), &env).unwrap();
    assert_eq!(config.telegram.unwrap().owner_id, 77);
}
