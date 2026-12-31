//! The desk helper's config file (`~/.config/letopis/desk.toml`): the hub URL, the token
//! reference, an optional CA cert and the `[ptt]` section. `~` expands to `$HOME`; the
//! token is a `file:` or `env:` reference — a literal token is refused, and the token
//! value never reaches `Debug`, an error text or the log.

use std::ffi::OsString;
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
    /// A `[ptt]` number is not finite or out of its range.
    #[error("{field} must be a finite number in {range}")]
    BadPtt {
        /// The field's config path, e.g. `ptt.min_seconds`.
        field: &'static str,
        /// The allowed range, for the message.
        range: &'static str,
    },
    /// No runtime directory: `$XDG_RUNTIME_DIR` is unset and no `--runtime-dir` was given.
    #[error("no runtime directory ($XDG_RUNTIME_DIR is not set)")]
    NoRuntimeDir,
}

/// The validated config: paths expanded against the home directory, token parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct DeskConfig {
    /// The hub's base URL, e.g. `https://letopis.example.com`.
    pub hub: String,
    /// Where the upload token comes from.
    pub token: TokenRef,
    /// A CA cert added to the client's roots (the hub's private cert, when it has one).
    pub ca_cert: Option<PathBuf>,
    /// The push-to-talk settings.
    pub ptt: PttConfig,
}

/// The `[ptt]` section, validated. `Debug` shows every field: none of them is a secret.
#[derive(Debug, Clone, PartialEq)]
pub struct PttConfig {
    /// Recordings shorter than this are dropped. 0 to 60, default 0.5.
    pub min_seconds: f64,
    /// `pw-record` stops itself after this many seconds (its `--sample-count` cap), so
    /// a stuck key cannot fill the runtime directory. 5 to 300, default 300.
    pub max_seconds: f64,
    /// Desktop notifications on/off. Default `true`.
    pub notify: bool,
}

impl Default for PttConfig {
    /// The defaults of the `[ptt]` section: 0.5 s, 300 s, notifications on.
    fn default() -> Self {
        Self {
            min_seconds: 0.5,
            max_seconds: 300.0,
            notify: true,
        }
    }
}

/// The whole file as written; paths are still raw strings.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    hub: String,
    token: String,
    ca_cert: Option<String>,
    #[serde(default)]
    ptt: RawPtt,
}

/// The `[ptt]` section as written; absent keys take the defaults below.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPtt {
    #[serde(default = "default_min_seconds")]
    min_seconds: f64,
    #[serde(default = "default_max_seconds")]
    max_seconds: f64,
    #[serde(default = "default_notify")]
    notify: bool,
}

fn default_min_seconds() -> f64 {
    0.5
}

impl Default for RawPtt {
    /// Hand-written: the derive would set zeros, but a missing section or key means the
    /// defaults of [`PttConfig`].
    fn default() -> Self {
        Self {
            min_seconds: default_min_seconds(),
            max_seconds: default_max_seconds(),
            notify: default_notify(),
        }
    }
}

fn default_max_seconds() -> f64 {
    300.0
}

fn default_notify() -> bool {
    true
}

/// Reads and validates the config at `path`, expanding `~` against `home`.
///
/// # Errors
///
/// [`ConfigError::Read`] when the file cannot be read, [`ConfigError::BadToml`] when it
/// is not valid TOML, [`ConfigError::BadHub`]/[`ConfigError::BadToken`]/
/// [`ConfigError::BadPtt`] when a value breaks a rule.
pub fn load(path: &Path, home: &Path) -> Result<DeskConfig, ConfigError> {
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
pub fn from_str(text: &str, home: &Path) -> Result<DeskConfig, ConfigError> {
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
    let ptt = PttConfig {
        min_seconds: raw.ptt.min_seconds,
        max_seconds: raw.ptt.max_seconds,
        notify: raw.ptt.notify,
    };
    validate_ptt(&ptt)?;
    Ok(DeskConfig {
        hub: hub.to_string(),
        token,
        ca_cert,
        ptt,
    })
}

/// The rules every `[ptt]` number follows: finite, `min_seconds` 0 to 60, `max_seconds`
/// 5 to 300 (300 s of 16 kHz mono s16 is 9.6 MB, under the hub's 12 MiB cap).
fn validate_ptt(ptt: &PttConfig) -> Result<(), ConfigError> {
    if !ptt.min_seconds.is_finite() || !(0.0..=60.0).contains(&ptt.min_seconds) {
        return Err(ConfigError::BadPtt {
            field: "ptt.min_seconds",
            range: "0 to 60",
        });
    }
    if !ptt.max_seconds.is_finite() || !(5.0..=300.0).contains(&ptt.max_seconds) {
        return Err(ConfigError::BadPtt {
            field: "ptt.max_seconds",
            range: "5 to 300",
        });
    }
    Ok(())
}

/// Parses a `file:`/`env:` token reference; anything else — including a literal token —
/// is refused without echoing the value.
fn parse_token_ref(raw: &str, home: &Path) -> Result<TokenRef, ConfigError> {
    letopis_client::parse_token_ref(raw, home).ok_or(ConfigError::BadToken)
}

/// The runtime directory: the `--runtime-dir` flag when given, else
/// `$XDG_RUNTIME_DIR/letopis-desk`. There is no fallback when the variable is unset.
///
/// # Errors
///
/// [`ConfigError::NoRuntimeDir`] when no flag and no `$XDG_RUNTIME_DIR` is available.
pub fn runtime_dir(flag: Option<PathBuf>, xdg: Option<OsString>) -> Result<PathBuf, ConfigError> {
    if let Some(dir) = flag {
        return Ok(dir);
    }
    let base = xdg
        .filter(|value| !value.is_empty())
        .ok_or(ConfigError::NoRuntimeDir)?;
    Ok(PathBuf::from(base).join("letopis-desk"))
}

/// The outbox directory: the flag when given, else `$XDG_STATE_HOME/letopis-desk/unsent`,
/// else `~/.local/state/letopis-desk/unsent`. Unlike the runtime directory it survives a
/// reboot, so an unsent recording waits there until sends it.
pub fn outbox_dir(flag: Option<PathBuf>, xdg_state: Option<OsString>, home: &Path) -> PathBuf {
    if let Some(dir) = flag {
        return dir;
    }
    match xdg_state.filter(|value| !value.is_empty()) {
        Some(base) => PathBuf::from(base).join("letopis-desk").join("unsent"),
        None => home.join(".local/state/letopis-desk/unsent"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full config file: every key, `~` paths, a file token, every `[ptt]` key.
    const FULL: &str = r#"
hub = "https://letopis.lan"
token = "file:~/.config/letopis/desk.token"
ca_cert = "~/.config/letopis/letopis-ca.crt"

[ptt]
min_seconds = 0.5
max_seconds = 120
notify = true
"#;

    /// Only the required keys: no `[ptt]` section at all.
    const MINIMAL: &str = r#"
hub = "https://letopis.lan"
token = "env:LETOPISTOKEN"
"#;

    #[test]
    fn a_full_config_parses() {
        let home = Path::new("/home/owner");
        let config = from_str(FULL, home).expect("the full config is valid");
        assert_eq!(config.hub, "https://letopis.lan");
        assert_eq!(
            config.token,
            TokenRef::File(home.join(".config/letopis/desk.token"))
        );
        assert_eq!(
            config.ca_cert,
            Some(home.join(".config/letopis/letopis-ca.crt"))
        );
        assert_eq!(
            config.ptt,
            PttConfig {
                min_seconds: 0.5,
                max_seconds: 120.0,
                notify: true,
            }
        );
    }

    #[test]
    fn ptt_defaults_apply() {
        let home = Path::new("/home/owner");
        let config = from_str(MINIMAL, home).expect("the minimal config is valid");
        assert_eq!(config.ptt, PttConfig::default());
        assert_eq!(config.ptt.min_seconds, 0.5);
        assert_eq!(config.ptt.max_seconds, 300.0);
        assert!(config.ptt.notify);
        // A partial `[ptt]` fills only what it states.
        let partial = from_str(
            r#"
hub = "http://letopis.lan"
token = "env:LETOPISTOKEN"

[ptt]
max_seconds = 10
"#,
            home,
        )
        .expect("a partial ptt section is valid");
        assert_eq!(partial.ptt.max_seconds, 10.0);
        assert_eq!(partial.ptt.min_seconds, 0.5);
        assert!(partial.ptt.notify);
    }

    #[test]
    fn a_literal_token_is_refused_and_never_echoed() {
        let home = Path::new("/home/owner");
        let secret = "sk-super-secret-token-value";
        let text = format!("hub = \"https://letopis.lan\"\ntoken = \"{secret}\"\n");
        let error = from_str(&text, home).expect_err("a literal token is refused");
        assert!(matches!(error, ConfigError::BadToken));
        // The refusal text never repeats the value.
        assert!(!error.to_string().contains(secret), "{error}");
        // An empty `file:` and a bad `env:` name are refused the same way.
        assert!(matches!(
            from_str("hub = \"https://x.dev\"\ntoken = \"file:\"\n", home),
            Err(ConfigError::BadToken)
        ));
        assert!(matches!(
            from_str("hub = \"https://x.dev\"\ntoken = \"env:bad name\"\n", home),
            Err(ConfigError::BadToken)
        ));
    }

    #[test]
    fn bad_hub_is_refused() {
        let home = Path::new("/home/owner");
        for hub in ["letopis.lan", "ftp://letopis.lan", "https://", "https:///x"] {
            let text = format!("hub = \"{hub}\"\ntoken = \"env:LETOPISTOKEN\"\n");
            assert!(
                matches!(from_str(&text, home), Err(ConfigError::BadHub)),
                "hub {hub} must be refused"
            );
        }
        // http and https with a host pass.
        assert!(from_str("hub = \"http://letopis.lan\"\ntoken = \"env:A\"\n", home).is_ok());
    }

    #[test]
    fn unknown_keys_are_refused() {
        let home = Path::new("/home/owner");
        assert!(matches!(
            from_str(&format!("{FULL}\nextra = 1\n"), home),
            Err(ConfigError::BadToml(_))
        ));
        assert!(matches!(
            from_str(&format!("{FULL}\n[ptt]\nsleep = 3\n"), home),
            Err(ConfigError::BadToml(_))
        ));
    }

    #[test]
    fn ptt_limits_are_checked() {
        let home = Path::new("/home/owner");
        for (key, value) in [
            ("min_seconds", "-1"),
            ("min_seconds", "61"),
            ("max_seconds", "4"),
            ("max_seconds", "301"),
        ] {
            let text = format!(
                "hub = \"https://letopis.lan\"\ntoken = \"env:A\"\n\n[ptt]\n{key} = {value}\n"
            );
            let error = from_str(&text, home).expect_err("{key} = {value} must be refused");
            assert!(matches!(error, ConfigError::BadPtt { .. }), "{error}");
        }
        // NaN is not finite, so it is refused too.
        assert!(matches!(
            from_str(
                "hub = \"https://letopis.lan\"\ntoken = \"env:A\"\n\n[ptt]\nmin_seconds = nan\n",
                home
            ),
            Err(ConfigError::BadPtt { .. })
        ));
        // The bounds themselves pass.
        assert!(from_str(
            "hub = \"https://letopis.lan\"\ntoken = \"env:A\"\n\n[ptt]\nmin_seconds = 0\nmax_seconds = 300\n",
            home
        )
        .is_ok());
    }

    #[test]
    fn debug_never_shows_the_token() {
        let home = Path::new("/home/owner");
        let config = from_str(FULL, home).expect("the full config is valid");
        let debug = format!("{:?}", config);
        // The reference kind only: never the path, never an env name.
        assert!(debug.contains("token: file"), "{debug}");
        assert!(!debug.contains("desk.token"), "{debug}");
        let env_config = from_str(MINIMAL, home).expect("the minimal config is valid");
        let env_debug = format!("{:?}", env_config);
        assert!(env_debug.contains("token: env"), "{env_debug}");
        assert!(!env_debug.contains("LETOPISTOKEN"), "{env_debug}");
    }

    #[test]
    fn a_missing_runtime_dir_variable_is_an_error() {
        // No flag, no variable: the exact error text, no fallback.
        let error = runtime_dir(None, None).expect_err("no runtime directory is an error");
        assert!(matches!(error, ConfigError::NoRuntimeDir));
        assert_eq!(
            error.to_string(),
            "no runtime directory ($XDG_RUNTIME_DIR is not set)"
        );
        // An empty variable counts as unset.
        assert!(runtime_dir(None, Some(OsString::from(""))).is_err());
        // The variable gives <XDG_RUNTIME_DIR>/letopis-desk; the flag wins over it.
        assert_eq!(
            runtime_dir(None, Some(OsString::from("/run/user/1000"))).expect("xdg is set"),
            Path::new("/run/user/1000/letopis-desk")
        );
        assert_eq!(
            runtime_dir(
                Some(PathBuf::from("/tmp/custom")),
                Some(OsString::from("/run/user/1000"))
            )
            .expect("the flag is used"),
            Path::new("/tmp/custom")
        );
    }

    #[test]
    fn the_outbox_dir_falls_back_to_home() {
        let home = Path::new("/home/owner");
        // The flag wins.
        assert_eq!(
            outbox_dir(Some(PathBuf::from("/tmp/unsent")), None, home),
            PathBuf::from("/tmp/unsent")
        );
        // $XDG_STATE_HOME when set; an empty one counts as unset.
        assert_eq!(
            outbox_dir(None, Some(OsString::from("/state")), home),
            Path::new("/state/letopis-desk/unsent")
        );
        assert_eq!(
            outbox_dir(None, Some(OsString::from("")), home),
            home.join(".local/state/letopis-desk/unsent")
        );
        // No variable: ~/.local/state, which survives a reboot.
        assert_eq!(
            outbox_dir(None, None, home),
            home.join(".local/state/letopis-desk/unsent")
        );
    }
}
