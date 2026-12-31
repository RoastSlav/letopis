//! The optional `[plugins]` section.

mod common;

use common::{BASE, env};
use letopis_config::{ConfigError, check_overlay, load_str, split_bootstrap};

fn with_plugins(body: &str) -> String {
    format!("{BASE}\n{body}\n")
}

/// 1. The dir and an entry with a config table load; no section means no plugins.
#[test]
fn a_plugins_section_loads() {
    let text = with_plugins(
        "[plugins]\ndir = \"/data/plugins\"\n[plugins.echo]\nenabled = true\nconfig = { a = 1 }\n",
    );
    let config = load_str(&text, &env()).unwrap();
    assert_eq!(
        config.plugins.dir.as_deref(),
        Some(std::path::Path::new("/data/plugins"))
    );
    let echo = &config.plugins.entries["echo"];
    assert!(echo.enabled);
    assert_eq!(echo.config["a"].as_integer(), Some(1));
    let none = load_str(BASE, &env()).unwrap();
    assert!(none.plugins.dir.is_none() && none.plugins.entries.is_empty());
}

/// 2. Bad names, wrong types and unknown keys are refused at their path.
#[test]
fn bad_entries_are_refused_at_their_path() {
    let path = |body: &str| match load_str(&with_plugins(body), &env()).unwrap_err() {
        ConfigError::Invalid { path, .. } => path,
        other => panic!("{other:?}"),
    };
    assert_eq!(path("[plugins.Echo]\nenabled = true"), "plugins.Echo");
    assert_eq!(path("[plugins.echo]\nenabled = 1"), "plugins.echo.enabled");
    assert_eq!(path("[plugins.echo]\nconfig = 3"), "plugins.echo.config");
    assert_eq!(path("[plugins.echo]\nnope = 3"), "plugins.echo.nope");
    assert_eq!(path("[plugins]\ndir = 3"), "plugins.dir");
}

/// 3. `plugins.dir` is a bootstrap key: the overlay may not set it, the file split keeps it.
#[test]
fn plugins_dir_is_a_bootstrap_key() {
    let overlay: toml::Table = "[plugins]\ndir = \"/x\"\n".parse().unwrap();
    let err = check_overlay(&overlay).unwrap_err();
    assert!(matches!(&err, ConfigError::Invalid { path, .. } if path == "plugins.dir"));
    let entries: toml::Table = "[plugins.echo]\nenabled = true\n".parse().unwrap();
    check_overlay(&entries).unwrap();
    let file: toml::Table = "[plugins]\ndir = \"/x\"\n[plugins.echo]\nenabled = true\n"
        .parse()
        .unwrap();
    let (bootstrap, rest) = split_bootstrap(&file);
    assert!(bootstrap["plugins"].as_table().unwrap().contains_key("dir"));
    assert!(!rest["plugins"].as_table().unwrap().contains_key("dir"));
}
