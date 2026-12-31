//! The `[channels]` section: the ordered home list.

mod common;

use common::{BASE, env};
use letopis_config::load_str;

/// 1. Without the section the home is Discord alone.
#[test]
fn the_default_home_is_discord() {
    let config = load_str(BASE, &env()).unwrap();
    assert_eq!(config.channels.home, vec!["discord".to_string()]);
}

/// 2. An explicit list is read; an empty list means no home.
#[test]
fn an_explicit_home_list_is_read() {
    let config = load_str(&format!("{BASE}\n[channels]\nhome = []\n"), &env()).unwrap();
    assert!(config.channels.home.is_empty());
    let config = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"discord\"]\n"),
        &env(),
    )
    .unwrap();
    assert_eq!(config.channels.home, vec!["discord".to_string()]);
}

/// 3. A platform that is not configured (Telegram without its section) is refused at
///    `channels.home`.
#[test]
fn an_unconfigured_platform_is_refused() {
    let err = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"telegram\"]\n"),
        &env(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.starts_with("channels.home"), "{err}");
}

/// 4. A platform listed twice is refused, and so is an empty name.
#[test]
fn duplicates_and_empty_names_are_refused() {
    let err = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"discord\", \"discord\"]\n"),
        &env(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("channels.home") && err.contains("twice"),
        "{err}"
    );
    let err = load_str(&format!("{BASE}\n[channels]\nhome = [\"\"]\n"), &env())
        .unwrap_err()
        .to_string();
    assert!(err.contains("channels.home"), "{err}");
}

/// 5. An unknown key in the section is refused.
#[test]
fn an_unknown_channels_key_is_refused() {
    let err = load_str(&format!("{BASE}\n[channels]\nhomes = []\n"), &env())
        .unwrap_err()
        .to_string();
    assert!(err.contains("channels"), "{err}");
}

/// 6. `app` is a home when `[web]` is configured: it loads, order kept.
#[test]
fn app_is_a_home_when_web_is_configured() {
    let config = load_str(
        &format!(
            "{BASE}\n[web]\nlisten = \"127.0.0.1:8791\"\n[channels]\nhome = [\"discord\", \"app\"]\n"
        ),
        &env(),
    )
    .unwrap();
    assert_eq!(
        config.channels.home,
        vec!["discord".to_string(), "app".to_string()],
        "the order is kept"
    );
}

/// 7. Without `[web]`, `app` is refused at `channels.home`: the error names the path,
///    never the entry.
#[test]
fn app_is_refused_without_web() {
    let err = load_str(
        &format!("{BASE}\n[channels]\nhome = [\"discord\", \"app\"]\n"),
        &env(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.starts_with("channels.home"), "{err}");
    assert!(!err.contains("app"), "{err}");
}
