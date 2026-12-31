//! The optional `[collector.<client>]` section.

mod common;

use common::{BASE, env};
use letopis_config::{ConfigError, load_layered, load_str};

fn with_collector(body: &str) -> String {
    format!("{BASE}\n{body}\n")
}

/// The path a refused section names, `None` when nothing was refused.
fn refused_path(text: &str) -> Option<String> {
    match load_str(text, &env()) {
        Err(ConfigError::Invalid { path, .. }) => Some(path),
        _ => None,
    }
}

/// 1. Both members with every key load and read back typed.
#[test]
fn a_full_collector_section_loads() {
    let text = with_collector(
        "[collector.laptop.firefox]\nenabled = true\nexclude_hosts = [\"bank.bg\"]\nkeep_query = false\n\
         [collector.laptop.folders]\nenabled = true\npaths = [\"~/Documents\", \"~/notes\"]\n\
         exclude = [\".git\", \"build\"]\nmax_files = 50000\nfollow_symlinks = false\n\
         text_extensions = [\"md\", \"txt\"]\n",
    );
    let config = load_str(&text, &env()).unwrap();
    let client = &config.collector.clients["laptop"];
    let firefox = client.firefox.clone().unwrap();
    assert_eq!(firefox.enabled, Some(true));
    assert_eq!(firefox.exclude_hosts, Some(vec!["bank.bg".to_string()]));
    assert_eq!(firefox.keep_query, Some(false));
    let folders = client.folders.clone().unwrap();
    assert_eq!(folders.enabled, Some(true));
    assert_eq!(
        folders.paths,
        Some(vec!["~/Documents".to_string(), "~/notes".to_string()])
    );
    assert_eq!(
        folders.exclude,
        Some(vec![".git".to_string(), "build".to_string()])
    );
    assert_eq!(folders.max_files, Some(50000));
    assert_eq!(folders.follow_symlinks, Some(false));
    assert_eq!(
        folders.text_extensions,
        Some(vec!["md".to_string(), "txt".to_string()])
    );
}

/// 2. No section means no clients.
#[test]
fn no_section_means_no_clients() {
    let config = load_str(BASE, &env()).unwrap();
    assert!(config.collector.clients.is_empty());
}

/// 3. A client name is `[a-z0-9-]`, 1-40 characters: `Laptop` and a 41-char name are
///    refused at their path.
#[test]
fn bad_client_names_are_refused_at_their_path() {
    assert_eq!(
        refused_path(&with_collector("[collector.Laptop]\n")).as_deref(),
        Some("collector.Laptop")
    );
    let long = "a".repeat(41);
    assert_eq!(
        refused_path(&with_collector(&format!("[collector.{long}]\n"))).as_deref(),
        Some(format!("collector.{long}").as_str())
    );
}

/// 3b. A leading `-` is allowed, as in an API client name: `[collector.-box]` loads.
#[test]
fn a_leading_dash_client_name_loads() {
    let config = load_str(&with_collector("[collector.-box]\n"), &env()).unwrap();
    assert!(config.collector.clients.contains_key("-box"));
}

/// 4. Unknown keys are refused at their path — `root` and `profile` stay in the
///    collector's own file, so they are not hub settings. The same holds directly under
///    the client, and a `firefox` or `folders` that is not a table.
#[test]
fn unknown_keys_are_refused_at_their_path() {
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.firefox]\nroot = \"/x\"\n"
        ))
        .as_deref(),
        Some("collector.laptop.firefox.root")
    );
    assert_eq!(
        refused_path(&with_collector("[collector.laptop.folders]\nnope = 3\n")).as_deref(),
        Some("collector.laptop.folders.nope")
    );
    assert_eq!(
        refused_path(&with_collector("[collector.laptop]\nnope = 3\n")).as_deref(),
        Some("collector.laptop.nope")
    );
    assert_eq!(
        refused_path(&with_collector("[collector.laptop]\nfirefox = \"x\"\n")).as_deref(),
        Some("collector.laptop.firefox")
    );
    assert_eq!(
        refused_path(&with_collector("[collector.laptop]\nfolders = 3\n")).as_deref(),
        Some("collector.laptop.folders")
    );
}

/// 5. Wrong types and empty list entries are refused at their path.
#[test]
fn wrong_types_are_refused_at_their_path() {
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.firefox]\nkeep_query = \"yes\"\n"
        ))
        .as_deref(),
        Some("collector.laptop.firefox.keep_query")
    );
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.folders]\npaths = \"x\"\n"
        ))
        .as_deref(),
        Some("collector.laptop.folders.paths")
    );
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.folders]\nmax_files = 0\n"
        ))
        .as_deref(),
        Some("collector.laptop.folders.max_files")
    );
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.firefox]\nexclude_hosts = [\"\"]\n"
        ))
        .as_deref(),
        Some("collector.laptop.firefox.exclude_hosts")
    );
}

/// 6. `folders.enabled = true` needs a non-empty `paths` in the same section; the error
///    names `…folders.paths`. Without it the source is off and loads.
#[test]
fn folders_enabled_needs_paths() {
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.folders]\nenabled = true\n"
        ))
        .as_deref(),
        Some("collector.laptop.folders.paths")
    );
    assert_eq!(
        refused_path(&with_collector(
            "[collector.laptop.folders]\nenabled = true\npaths = []\n"
        ))
        .as_deref(),
        Some("collector.laptop.folders.paths")
    );
    let config = load_str(
        &with_collector("[collector.laptop.folders]\nenabled = false\n"),
        &env(),
    )
    .unwrap();
    assert_eq!(
        config.collector.clients["laptop"]
            .folders
            .clone()
            .unwrap()
            .enabled,
        Some(false)
    );
}

/// 7. The database overlay layers over the file: the overlay's `keep_query` wins and its
///    `exclude_hosts` joins the file's member.
#[test]
fn the_database_overlay_layers_over_the_file() {
    let file = with_collector("[collector.laptop.firefox]\nkeep_query = false\n");
    let overlay: toml::Table =
        "[collector.laptop.firefox]\nkeep_query = true\nexclude_hosts = [\"bank.bg\"]\n"
            .parse()
            .unwrap();
    let config = load_layered(
        &file,
        &overlay,
        &env(),
        &letopis_config::SecretValues::new(),
        letopis_config::ResolveMode::Lenient,
    )
    .unwrap();
    let firefox = config.collector.clients["laptop"].firefox.clone().unwrap();
    assert_eq!(firefox.keep_query, Some(true));
    assert_eq!(firefox.exclude_hosts, Some(vec!["bank.bg".to_string()]));
}

/// 8. An error never echoes a value from the file: a bad list with
///    `"SECRET-PATH-123"` in it names the path and the shape only.
#[test]
fn an_error_never_echoes_a_value() {
    let err = load_str(
        &with_collector(
            "[collector.laptop.firefox]\nexclude_hosts = [\"SECRET-PATH-123\", \"\"]\n",
        ),
        &env(),
    )
    .unwrap_err();
    let shown = format!("{err}");
    assert!(!shown.contains("SECRET-PATH-123"), "{shown}");
}
