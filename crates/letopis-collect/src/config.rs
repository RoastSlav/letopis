//! The collector's config file (`~/.config/letopis/collect.toml`): the hub URL, the token
//! reference, an optional CA cert, and per-source sections. `~` expands to `$HOME`; the
//! token is a `file:` or `env:` reference — a literal token is refused. The token itself
//! is read at upload time, never during parsing.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

pub use letopis_client::{TokenRef, expand_tilde};

/// Why a config was refused. No variant carries a config value: the token must never
/// reach an error text (rules: secrets are never printed).
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The config file could not be read.
    #[error("cannot read config {}: {source}", path.display())]
    Read {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not valid TOML. Only the message is kept, never the input: a TOML
    /// error snippet can repeat the lines around the fault, which may hold a token.
    #[error("config is not valid TOML: {0}")]
    BadToml(String),
    /// `hub` is missing or not an `http://`/`https://` URL.
    #[error("hub must be an http:// or https:// URL")]
    BadHub,
    /// `token` is not a `file:<path>` or `env:<NAME>` reference.
    #[error("token must be file:<path> or env:<NAME>; a literal token is refused")]
    BadToken,
    /// A required field is empty.
    #[error("{field} must not be empty")]
    EmptyField {
        /// The field's config path, e.g. `firefox.profile`.
        field: &'static str,
    },
}

/// The validated config: paths expanded against the home directory, token parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectConfig {
    /// The hub's base URL, e.g. `https://letopis.example.com`.
    pub hub: String,
    /// Where the upload token comes from.
    pub token: TokenRef,
    /// A CA cert added to the client's roots (the hub's private cert, when it has one).
    pub ca_cert: Option<PathBuf>,
    /// The Firefox source's settings.
    pub firefox: FirefoxConfig,
    /// The folders source's settings.
    pub folders: FoldersConfig,
}

/// The `[firefox]` section, validated.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FirefoxConfig {
    /// Whether the source runs at all (default `true`).
    pub enabled: bool,
    /// Forces the Firefox root; default `~/.config/mozilla/firefox`, then
    /// `~/.mozilla/firefox`.
    pub root: Option<PathBuf>,
    /// Forces the profile directory name.
    pub profile: Option<String>,
    /// Hosts whose visits are skipped; suffix match on a label boundary (`bank.bg`
    /// excludes `online.bank.bg`, not `mybank.bg`).
    pub exclude_hosts: Vec<String>,
    /// Keep the query string and fragment in `location` (default: drop them).
    pub keep_query: bool,
}

/// The structural directory names skipped when `[folders]` sets no `exclude`: they
/// are build artefacts and caches, not a word list.
pub const DEFAULT_FOLDER_EXCLUDE: [&str; 4] = [".git", "node_modules", "target", ".cache"];
/// The extensions whose beginning text is sent when `[folders]` sets no list;
/// matched case-insensitively.
pub const DEFAULT_TEXT_EXTENSIONS: [&str; 8] =
    ["md", "txt", "org", "csv", "json", "toml", "yaml", "yml"];

/// The `[folders]` section, validated: the read-only document archive.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FoldersConfig {
    /// Whether the source runs at all. Default `false`: `[folders]` absent means off.
    pub enabled: bool,
    /// The roots to walk, `~` expanded.
    pub paths: Vec<PathBuf>,
    /// Directory names skipped anywhere; the config's list replaces the defaults.
    pub exclude: Vec<String>,
    /// The most files one walk takes; the walk stops with a warning at it.
    pub max_files: usize,
    /// Follow symlinks; default `false`, then symlinked files and dirs are skipped.
    pub follow_symlinks: bool,
    /// Extensions whose beginning text is sent; matched case-insensitively.
    pub text_extensions: Vec<String>,
}

/// The whole file as written; paths are still raw strings.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    hub: String,
    token: String,
    ca_cert: Option<String>,
    #[serde(default)]
    firefox: RawFirefox,
    #[serde(default)]
    folders: RawFolders,
}

/// The `[firefox]` section as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFirefox {
    #[serde(default = "default_true")]
    enabled: bool,
    root: Option<String>,
    profile: Option<String>,
    #[serde(default)]
    exclude_hosts: Vec<String>,
    #[serde(default)]
    keep_query: bool,
}

impl Default for RawFirefox {
    /// Hand-written: the derive would set `enabled = false`, but a missing section means
    /// the source is on.
    fn default() -> Self {
        Self {
            enabled: true,
            root: None,
            profile: None,
            exclude_hosts: Vec::new(),
            keep_query: false,
        }
    }
}

/// The `[folders]` section as written: absent keys take the defaults below.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFolders {
    /// Default `false`: `[folders]` absent means the source is off.
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    paths: Vec<String>,
    /// `None` (absent) keeps [`DEFAULT_FOLDER_EXCLUDE`]; a list present replaces it.
    exclude: Option<Vec<String>>,
    #[serde(default = "default_max_files")]
    max_files: usize,
    #[serde(default)]
    follow_symlinks: bool,
    /// `None` (absent) keeps [`DEFAULT_TEXT_EXTENSIONS`]; a list present replaces it.
    text_extensions: Option<Vec<String>>,
}

impl Default for RawFolders {
    /// Hand-written: the derive would set `max_files = 0`, but a missing section
    /// means the default limit, and the source is off.
    fn default() -> Self {
        Self {
            enabled: false,
            paths: Vec::new(),
            exclude: None,
            max_files: default_max_files(),
            follow_symlinks: false,
            text_extensions: None,
        }
    }
}

fn default_max_files() -> usize {
    50_000
}

fn default_true() -> bool {
    true
}

/// Reads and validates the config at `path`, expanding `~` against `home`.
///
/// # Errors
///
/// [`ConfigError::Read`] when the file cannot be read, [`ConfigError::BadToml`] when it
/// is not valid TOML, [`ConfigError::BadHub`]/[`ConfigError::BadToken`]/
/// [`ConfigError::EmptyField`] when a value breaks a rule.
pub fn load(path: &Path, home: &Path) -> Result<CollectConfig, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    from_str(&text, home)
}

/// Parses config text (the rules of [`load`]); the CLI and tests use it directly.
///
/// # Errors
///
/// As [`load`], minus the file-read error.
pub fn from_str(text: &str, home: &Path) -> Result<CollectConfig, ConfigError> {
    let raw: RawConfig =
        toml::from_str(text).map_err(|e| ConfigError::BadToml(e.message().to_string()))?;
    let hub = raw.hub.trim();
    // http(s):// with a non-empty host after the scheme.
    let is_http = hub
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case("http://"))
        && hub[7..].chars().next().is_some_and(|c| c != '/');
    let is_https = hub
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case("https://"))
        && hub[8..].chars().next().is_some_and(|c| c != '/');
    if !is_http && !is_https {
        return Err(ConfigError::BadHub);
    }
    let token = parse_token_ref(&raw.token, home)?;
    let ca_cert = raw.ca_cert.as_deref().map(|path| expand_tilde(path, home));
    let root = match &raw.firefox.root {
        Some(path) => {
            let expanded = expand_tilde(path, home);
            if path.trim().is_empty() {
                return Err(ConfigError::EmptyField {
                    field: "firefox.root",
                });
            }
            Some(expanded)
        }
        None => None,
    };
    let profile = match &raw.firefox.profile {
        Some(name) if name.trim().is_empty() => {
            return Err(ConfigError::EmptyField {
                field: "firefox.profile",
            });
        }
        other => other.clone(),
    };
    if raw.firefox.exclude_hosts.iter().any(String::is_empty) {
        return Err(ConfigError::EmptyField {
            field: "firefox.exclude_hosts",
        });
    }
    Ok(CollectConfig {
        hub: hub.to_string(),
        token,
        ca_cert,
        firefox: FirefoxConfig {
            enabled: raw.firefox.enabled,
            root,
            profile,
            exclude_hosts: raw.firefox.exclude_hosts.clone(),
            keep_query: raw.firefox.keep_query,
        },
        folders: parse_folders(&raw.folders, home)?,
    })
}

/// Parses the `[folders]` section: an `exclude` or `text_extensions` list present
/// replaces the defaults, absent keeps them; paths expand against `home`; the combined
/// values are checked through [`validate_folders`].
fn parse_folders(raw: &RawFolders, home: &Path) -> Result<FoldersConfig, ConfigError> {
    let exclude = match &raw.exclude {
        Some(list) => list.clone(),
        None => DEFAULT_FOLDER_EXCLUDE
            .iter()
            .map(|name| name.to_string())
            .collect(),
    };
    let text_extensions = match &raw.text_extensions {
        Some(list) => list.clone(),
        None => DEFAULT_TEXT_EXTENSIONS
            .iter()
            .map(|ext| ext.to_string())
            .collect(),
    };
    let folders = FoldersConfig {
        enabled: raw.enabled,
        paths: raw
            .paths
            .iter()
            .map(|path| expand_tilde(path, home))
            .collect(),
        exclude,
        max_files: raw.max_files,
        follow_symlinks: raw.follow_symlinks,
        text_extensions,
    };
    validate_folders(&folders)?;
    Ok(folders)
}

/// The rules every `[folders]` value follows, whether it came from the file or from
/// the hub's answer: `enabled` needs non-empty `paths`, no list entry may be empty or
/// whitespace, `max_files` must be at least one. The file parser and the hub merge both
/// check through this one function, so the two can never diverge.
pub(crate) fn validate_folders(folders: &FoldersConfig) -> Result<(), ConfigError> {
    if folders.enabled && folders.paths.is_empty() {
        return Err(ConfigError::EmptyField {
            field: "folders.paths",
        });
    }
    if folders
        .paths
        .iter()
        .any(|path| path.to_string_lossy().trim().is_empty())
    {
        return Err(ConfigError::EmptyField {
            field: "folders.paths",
        });
    }
    if folders.max_files == 0 {
        return Err(ConfigError::EmptyField {
            field: "folders.max_files",
        });
    }
    if folders.exclude.iter().any(|name| name.trim().is_empty()) {
        return Err(ConfigError::EmptyField {
            field: "folders.exclude",
        });
    }
    if folders
        .text_extensions
        .iter()
        .any(|ext| ext.trim().is_empty())
    {
        return Err(ConfigError::EmptyField {
            field: "folders.text_extensions",
        });
    }
    Ok(())
}

/// Parses a `file:`/`env:` token reference; anything else — including a literal token —
/// is refused without echoing the value.
fn parse_token_ref(raw: &str, home: &Path) -> Result<TokenRef, ConfigError> {
    letopis_client::parse_token_ref(raw, home).ok_or(ConfigError::BadToken)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full config file: every key, `~` paths, a file token.
    const FULL: &str = r#"
hub = "https://letopis.lan"
token = "file:~/.config/letopis/collect.token"
ca_cert = "~/.config/letopis/letopis-ca.crt"

[firefox]
enabled = true
root = "~/.config/mozilla/firefox"
profile = "4kyovssn.default-release"
exclude_hosts = ["bank.bg"]
keep_query = false
"#;

    #[test]
    fn full_config_parses() {
        let home = Path::new("/home/owner");
        let config = from_str(FULL, home).expect("the full config is valid");
        assert_eq!(config.hub, "https://letopis.lan");
        assert_eq!(
            config.token,
            TokenRef::File(home.join(".config/letopis/collect.token"))
        );
        assert_eq!(
            config.ca_cert,
            Some(home.join(".config/letopis/letopis-ca.crt"))
        );
        assert!(config.firefox.enabled);
        assert_eq!(
            config.firefox.root,
            Some(home.join(".config/mozilla/firefox"))
        );
        assert_eq!(
            config.firefox.profile.as_deref(),
            Some("4kyovssn.default-release")
        );
        assert_eq!(config.firefox.exclude_hosts, ["bank.bg"]);
        assert!(!config.firefox.keep_query);
    }

    #[test]
    fn defaults_fill_an_empty_firefox_section() {
        let config = from_str(
            "hub = \"http://h\"\ntoken = \"env:LETOPIS_T\"",
            Path::new("/h"),
        )
        .expect("hub and env token are enough");
        assert!(config.firefox.enabled);
        assert_eq!(config.firefox.root, None);
        assert!(config.firefox.exclude_hosts.is_empty());
        assert!(!config.firefox.keep_query);
        assert_eq!(config.token, TokenRef::Env("LETOPIS_T".to_string()));
    }

    #[test]
    fn literal_token_is_refused_and_never_echoed() {
        let err = from_str(
            "hub = \"https://h\"\ntoken = \"super-secret-literal\"",
            Path::new("/h"),
        )
        .expect_err("a literal token is refused");
        assert!(matches!(err, ConfigError::BadToken));
        let text = err.to_string();
        assert!(
            !text.contains("super-secret-literal"),
            "the error text must not carry the token: {text}"
        );
    }

    #[test]
    fn empty_and_malformed_token_refs_are_refused() {
        for token in ["file:", "env:", "file:  ", "env:has space"] {
            let text = format!("hub = \"https://h\"\ntoken = \"{token}\"");
            let err = from_str(&text, Path::new("/h")).expect_err("a broken ref is refused");
            assert!(
                matches!(err, ConfigError::BadToken),
                "{token} must be BadToken"
            );
        }
    }

    #[test]
    fn tilde_expands_to_home() {
        let home = Path::new("/home/owner");
        assert_eq!(expand_tilde("~", home), home);
        assert_eq!(expand_tilde("~/x/y", home), home.join("x/y"));
        assert_eq!(expand_tilde("/abs/x", home), PathBuf::from("/abs/x"));
        assert_eq!(expand_tilde("relative", home), PathBuf::from("relative"));
    }

    #[test]
    fn bad_hub_is_refused() {
        for hub in ["", "letopis.lan", "ftp://h", "https://"] {
            let text = format!("hub = \"{hub}\"\ntoken = \"env:T\"");
            let err = from_str(&text, Path::new("/h")).expect_err("a bad hub is refused");
            assert!(matches!(err, ConfigError::BadHub), "{hub:?} must be BadHub");
        }
    }

    #[test]
    fn empty_profile_and_exclude_entries_are_refused() {
        let err = from_str(
            "hub = \"https://h\"\ntoken = \"env:T\"\n[firefox]\nprofile = \"\"",
            Path::new("/h"),
        )
        .expect_err("an empty profile is refused");
        assert!(matches!(err, ConfigError::EmptyField { .. }));
        let err = from_str(
            "hub = \"https://h\"\ntoken = \"env:T\"\n[firefox]\nexclude_hosts = [\"\"]",
            Path::new("/h"),
        )
        .expect_err("an empty exclude host is refused");
        assert!(matches!(err, ConfigError::EmptyField { .. }));
    }

    #[test]
    fn unknown_keys_are_refused() {
        let err = from_str(
            "hub = \"https://h\"\ntoken = \"env:T\"\nextra = 1",
            Path::new("/h"),
        )
        .expect_err("an unknown key is refused");
        assert!(matches!(err, ConfigError::BadToml(_)));
    }

    #[test]
    fn toml_error_keeps_only_the_message() {
        // A syntax error two lines below a token-like value: the full TOML error repeats
        // the surrounding lines as a snippet, our message must keep only the message.
        let text = "hub = \"https://h\"\ntoken = \"file:secret.txt\"\nca_cert = = broken\n";
        let err = from_str(text, Path::new("/h")).expect_err("broken TOML is refused");
        let ConfigError::BadToml(message) = err else {
            panic!("expected BadToml, got {err:?}");
        };
        assert!(
            !message.contains("secret.txt"),
            "the snippet leaked the token line: {message}"
        );
    }

    #[test]
    fn folders_absent_means_disabled_with_the_defaults() {
        let config = from_str(
            "hub = \"https://h\"\ntoken = \"env:LETOPIS_T\"",
            Path::new("/h"),
        )
        .expect("hub and env token are enough");
        assert!(!config.folders.enabled);
        assert!(config.folders.paths.is_empty());
        assert_eq!(
            config.folders.exclude,
            DEFAULT_FOLDER_EXCLUDE.map(|name| name.to_string())
        );
        assert_eq!(config.folders.max_files, 50_000);
        assert!(!config.folders.follow_symlinks);
        assert_eq!(
            config.folders.text_extensions,
            DEFAULT_TEXT_EXTENSIONS.map(|ext| ext.to_string())
        );
    }

    #[test]
    fn folders_section_parses_and_its_lists_replace_the_defaults() {
        let text = "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nenabled = true\npaths = [\"~/Documents\", \"/srv/docs\"]\nexclude = [\"build\"]\nmax_files = 10\nfollow_symlinks = true\ntext_extensions = [\"md\", \"TXT\"]";
        let config = from_str(text, Path::new("/home/owner")).expect("the folders config is valid");
        assert!(config.folders.enabled);
        assert_eq!(
            config.folders.paths,
            [
                PathBuf::from("/home/owner/Documents"),
                PathBuf::from("/srv/docs")
            ]
        );
        // The config's exclude replaces the defaults; text_extensions is kept as written.
        assert_eq!(config.folders.exclude, ["build"]);
        assert_eq!(config.folders.max_files, 10);
        assert!(config.folders.follow_symlinks);
        assert_eq!(config.folders.text_extensions, ["md", "TXT"]);
    }

    #[test]
    fn folders_bad_values_are_refused() {
        for text in [
            // enabled without paths
            "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nenabled = true",
            // an empty path entry
            "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nenabled = true\npaths = [\"ok\", \"\"]",
            // an empty exclude entry
            "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nexclude = [\"\"]",
            // an empty text_extensions entry
            "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\ntext_extensions = [\"md\", \" \"]",
            // zero max_files
            "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nmax_files = 0",
        ] {
            let err =
                from_str(text, Path::new("/h")).expect_err("a broken folders value is refused");
            assert!(
                matches!(err, ConfigError::EmptyField { .. }),
                "{text:?} must be EmptyField, got {err:?}"
            );
        }
    }

    #[test]
    fn validate_folders_is_the_rule_parse_folders_uses() {
        let home = Path::new("/home/owner");
        let default_exclude: Vec<String> = DEFAULT_FOLDER_EXCLUDE
            .iter()
            .map(|name| name.to_string())
            .collect();
        let default_extensions: Vec<String> = DEFAULT_TEXT_EXTENSIONS
            .iter()
            .map(|ext| ext.to_string())
            .collect();
        // The same bad values are refused through the file parser and through
        // validate_folders directly: one rule, checked in both places.
        let cases: Vec<(FoldersConfig, &str)> = vec![
            (
                FoldersConfig {
                    enabled: true,
                    max_files: 50_000,
                    exclude: default_exclude.clone(),
                    text_extensions: default_extensions.clone(),
                    ..FoldersConfig::default()
                },
                "[folders]\nenabled = true",
            ),
            (
                FoldersConfig {
                    enabled: true,
                    paths: vec![PathBuf::from("/ok"), PathBuf::from("")],
                    max_files: 50_000,
                    exclude: default_exclude.clone(),
                    text_extensions: default_extensions.clone(),
                    ..FoldersConfig::default()
                },
                "[folders]\nenabled = true\npaths = [\"/ok\", \"\"]",
            ),
            (
                FoldersConfig {
                    exclude: vec![String::new()],
                    max_files: 50_000,
                    text_extensions: default_extensions.clone(),
                    ..FoldersConfig::default()
                },
                "[folders]\nexclude = [\"\"]",
            ),
            (
                FoldersConfig {
                    text_extensions: vec!["md".to_string(), " ".to_string()],
                    max_files: 50_000,
                    exclude: default_exclude.clone(),
                    ..FoldersConfig::default()
                },
                "[folders]\ntext_extensions = [\"md\", \" \"]",
            ),
            (
                FoldersConfig {
                    max_files: 0,
                    exclude: default_exclude.clone(),
                    text_extensions: default_extensions.clone(),
                    ..FoldersConfig::default()
                },
                "[folders]\nmax_files = 0",
            ),
        ];
        for (folders, section) in cases {
            assert!(
                validate_folders(&folders).is_err(),
                "{folders:?} must be refused"
            );
            let text = format!("hub = \"https://h\"\ntoken = \"env:T\"\n{section}");
            let err = from_str(&text, home).expect_err("the file parser refuses it too");
            assert!(
                matches!(err, ConfigError::EmptyField { .. }),
                "{section:?} must be EmptyField, got {err:?}"
            );
        }
        // A good value passes both.
        let good = FoldersConfig {
            enabled: true,
            paths: vec![PathBuf::from("/home/owner/Documents")],
            max_files: 10,
            exclude: vec!["build".to_string()],
            text_extensions: vec!["md".to_string()],
            ..FoldersConfig::default()
        };
        assert!(validate_folders(&good).is_ok());
        let text = "hub = \"https://h\"\ntoken = \"env:T\"\n[folders]\nenabled = true\npaths = [\"/ok\"]\nmax_files = 10\nexclude = [\"build\"]\ntext_extensions = [\"md\"]";
        assert!(from_str(text, home).is_ok());
    }
}
