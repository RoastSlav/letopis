//! Where the collector's settings come from: at the start of every `run` the
//! collector asks the hub for its stored `[collector.<client>]` section
//! (`GET /v1/collect/settings`) and lets what the hub say override the file's
//! `[firefox]` and `[folders]` keys. The user's machine-local choices — `hub`,
//! `token`, `ca_cert`, the Firefox `root` and `profile` — always stay in the file.
//! [`resolve`] is the single entry the binary calls; it always returns the config
//! (merged on success, untouched on any failure) with the [`Settings`] that say
//! where the settings came from.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::config::{self, CollectConfig};
use crate::upload;

/// Where the settings came from: the hub's answer, applied at least in part, or
/// the local file, for a [`Reason`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settings {
    /// The hub's answer was applied.
    Remote(Applied),
    /// The file's settings were used, for this reason.
    Local(Reason),
}

/// Which members the hub's answer supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// The hub sent a `firefox` member.
    pub firefox: bool,
    /// The hub sent a `folders` member.
    pub folders: bool,
}

/// Why the file's settings were used instead of the hub's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// `--no-hub-settings`: the hub was never asked.
    Disabled,
    /// The hub answered 404 with its own `{"error": "not found"}` body, or an
    /// answer that supplies no member at all.
    NoSection,
    /// The hub could not be reached, timed out, answered 5xx, a 3xx, a non-JSON
    /// body, or a 404 that is not the hub's own (a proxy that does not forward
    /// the route answers one of its own) — or a token or CA problem stopped the
    /// request. The upload step's own words come with the problem (they name the
    /// file, never the token value); the binary prints them on stderr after the
    /// settings line.
    Unreachable(Option<String>),
    /// The hub refused the token (401 or 403).
    Rejected,
    /// The hub's answer was not valid: unknown keys, a wrong shape, or values
    /// that break the file's own rules. The whole answer is ignored.
    Invalid,
}

/// The detail a 404 that is not the hub's own carries: the address answered, but
/// not as Letopis — a proxy that does not forward the route answers a 404 of its
/// own (nginx answering plain text "not found"), and the file would then send
/// what the user excluded in the hub.
const NOT_LETOPIS_404: &str =
    "the address answered, but not as Letopis: does the proxy forward /v1/collect/settings?";

/// The hub's answer: only the two members, each an optional object. Unknown keys
/// anywhere are refused (`deny_unknown_fields`): a hub that sends machine-local
/// keys (`root`, `profile`, `hub`, …) is wrong and the whole answer is ignored.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteSettings {
    firefox: Option<RemoteFirefox>,
    folders: Option<RemoteFolders>,
}

/// The hub's `firefox` member: the keys the file may set for this source, minus
/// `root` and `profile`, which are machine-local and never come from the hub.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteFirefox {
    enabled: Option<bool>,
    exclude_hosts: Option<Vec<String>>,
    keep_query: Option<bool>,
}

/// The hub's `folders` member: every key the file may set for the source.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteFolders {
    enabled: Option<bool>,
    paths: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
    max_files: Option<usize>,
    follow_symlinks: Option<bool>,
    text_extensions: Option<Vec<String>>,
}

/// Applies the hub's answer over the file config: every key present replaces the
/// file's, absent keys keep it; `firefox.root` and `firefox.profile` are never
/// touched. Hub paths expand `~` against `home`. The combined `[folders]` is
/// checked with the file's own rules ([`config::validate_folders`]); an empty
/// path entry or a rule failure makes the whole answer [`Reason::Invalid`] —
/// nothing is applied and the caller keeps the untouched config.
pub(crate) fn merge(
    config: CollectConfig,
    body: &Value,
    home: &Path,
) -> Result<(CollectConfig, Applied), Reason> {
    let remote: RemoteSettings =
        serde_json::from_value(body.clone()).map_err(|_| Reason::Invalid)?;
    let mut config = config;
    let mut applied = Applied {
        firefox: false,
        folders: false,
    };
    if let Some(firefox) = &remote.firefox {
        applied.firefox = true;
        if let Some(enabled) = firefox.enabled {
            config.firefox.enabled = enabled;
        }
        if let Some(hosts) = &firefox.exclude_hosts {
            config.firefox.exclude_hosts = hosts.clone();
        }
        if let Some(keep_query) = firefox.keep_query {
            config.firefox.keep_query = keep_query;
        }
    }
    if let Some(folders) = &remote.folders {
        applied.folders = true;
        if let Some(enabled) = folders.enabled {
            config.folders.enabled = enabled;
        }
        config.folders.paths = match &folders.paths {
            Some(raw) => {
                let mut paths = Vec::with_capacity(raw.len());
                for path in raw {
                    if path.trim().is_empty() {
                        return Err(Reason::Invalid);
                    }
                    paths.push(config::expand_tilde(path, home));
                }
                paths
            }
            None => config.folders.paths.clone(),
        };
        if let Some(exclude) = &folders.exclude {
            config.folders.exclude = exclude.clone();
        }
        if let Some(max_files) = folders.max_files {
            config.folders.max_files = max_files;
        }
        if let Some(follow_symlinks) = folders.follow_symlinks {
            config.folders.follow_symlinks = follow_symlinks;
        }
        if let Some(text_extensions) = &folders.text_extensions {
            config.folders.text_extensions = text_extensions.clone();
        }
    }
    config::validate_folders(&config.folders).map_err(|_| Reason::Invalid)?;
    Ok((config, applied))
}

/// Asks the hub for this config's settings: `GET {hub}/v1/collect/settings` with the
/// bearer token, one attempt, no backoff — a missing hub must not delay a scheduled
/// run; the next hourly run tries again. Redirects are never followed: any 3xx is
/// [`Reason::Unreachable`], so one ending in a 404 does not read as "no section".
/// A 404 counts as "no section" only when its body is the hub's own JSON
/// `{"error": "not found"}`; any other 404 (a proxy that does not forward the route
/// answers one of its own) is [`Reason::Unreachable`] carrying [`NOT_LETOPIS_404`],
/// so nothing is sent with settings the hub may have excluded. The client and the
/// token are the upload's own (`upload::build_client`, `upload::load_token`), shared
/// so there is no second copy. The response body is never printed, and no error
/// carries a token value: a token or CA problem is [`Reason::Unreachable`] carrying
/// the upload step's own words — they name the file, never the token — and the
/// binary prints them on stderr after the settings line. The upload step is never
/// reached on a settings failure, so it cannot report them instead.
async fn fetch(config: &CollectConfig) -> Result<Option<Value>, Reason> {
    let token =
        upload::load_token(&config.token).map_err(|e| Reason::Unreachable(Some(e.to_string())))?;
    let client = upload::build_client(config.ca_cert.as_deref(), reqwest::redirect::Policy::none())
        .map_err(|e| Reason::Unreachable(Some(e.to_string())))?;
    let url = format!("{}/v1/collect/settings", config.hub.trim_end_matches('/'));
    let response = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|_| Reason::Unreachable(None))?;
    let status = response.status();
    if status.as_u16() == 404 {
        // Only the hub's own 404 means "no section": the body must be JSON and
        // the hub's `{"error": "not found"}`. A proxy that does not forward the
        // route answers a 404 of its own — and the file would then send what the
        // owner excluded in the hub.
        let bytes = response
            .bytes()
            .await
            .map_err(|_| Reason::Unreachable(None))?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Reason::Unreachable(Some(NOT_LETOPIS_404.to_string())))?;
        if value == serde_json::json!({ "error": "not found" }) {
            // An older hub without the route answers its own 404: the file is used.
            return Ok(None);
        }
        return Err(Reason::Unreachable(Some(NOT_LETOPIS_404.to_string())));
    }
    if matches!(status.as_u16(), 401 | 403) {
        return Err(Reason::Rejected);
    }
    if !status.is_success() {
        return Err(Reason::Unreachable(None));
    }
    // A 200 whose body is any valid JSON reaches `merge`, which alone decides that
    // a non-object is [`Reason::Invalid`]; a body that is not JSON is
    // [`Reason::Unreachable`].
    let bytes = response
        .bytes()
        .await
        .map_err(|_| Reason::Unreachable(None))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| Reason::Unreachable(None))?;
    Ok(Some(value))
}

/// The single entry the binary calls: with `enabled == false` the hub is never asked
/// and the file config comes back with [`Reason::Disabled`]; otherwise the hub is
/// asked and its answer is merged over the file's. Every failure returns the
/// untouched file config with the matching [`Reason`]; an answer that supplies no
/// member at all is [`Reason::NoSection`], like the hub's own 404.
pub async fn resolve(
    config: CollectConfig,
    home: &Path,
    enabled: bool,
) -> (CollectConfig, Settings) {
    if !enabled {
        return (config, Settings::Local(Reason::Disabled));
    }
    match fetch(&config).await {
        Err(reason) => (config, Settings::Local(reason)),
        Ok(None) => (config, Settings::Local(Reason::NoSection)),
        Ok(Some(body)) => match merge(config.clone(), &body, home) {
            Ok((merged, applied)) => {
                if applied.firefox || applied.folders {
                    (merged, Settings::Remote(applied))
                } else {
                    // An answer that supplies nothing is "no section".
                    (merged, Settings::Local(Reason::NoSection))
                }
            }
            Err(reason) => (config, Settings::Local(reason)),
        },
    }
}

/// Whether the settings outcome is a hard failure — the hub's settings could not be
/// read ([`Reason::Unreachable`], [`Reason::Rejected`], [`Reason::Invalid`]): the
/// line goes to stderr with the cause, and a real run stops. [`Reason::Disabled`]
/// and [`Reason::NoSection`] are not failures: the file is used as written.
pub fn failed(settings: &Settings) -> bool {
    matches!(
        settings,
        Settings::Local(Reason::Unreachable(_))
            | Settings::Local(Reason::Rejected)
            | Settings::Local(Reason::Invalid)
    )
}

/// Whether a run must stop before it reads any source: a hard failure stops a real
/// run — a run that cannot learn its settings sends nothing, so the hub's exclusions
/// are never silently missed — while a dry run sends nothing anyway and goes on with
/// the local file.
pub fn stops(settings: &Settings, dry_run: bool) -> bool {
    !dry_run && failed(settings)
}

/// The cause a hard failure carries: the upload step's own words for a token or CA
/// problem, `None` otherwise. Never holds a token value.
pub fn detail(settings: &Settings) -> Option<String> {
    match settings {
        Settings::Local(Reason::Unreachable(detail)) => detail.clone(),
        Settings::Remote(_)
        | Settings::Local(Reason::Disabled)
        | Settings::Local(Reason::NoSection)
        | Settings::Local(Reason::Rejected)
        | Settings::Local(Reason::Invalid) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The home the fixtures expand `~` against.
    fn home() -> &'static Path {
        Path::new("/home/owner")
    }

    /// The file config the hub answers are merged over: firefox on with a root, a
    /// profile and one excluded host; folders off (absent).
    fn base_config() -> CollectConfig {
        config::from_str(
            "hub = \"https://letopis.lan\"\ntoken = \"file:~/collect.token\"\n[firefox]\nenabled = true\nroot = \"~/.config/mozilla/firefox\"\nprofile = \"prof\"\nexclude_hosts = [\"bank.bg\"]\nkeep_query = false\n",
            home(),
        )
        .expect("the base config is valid")
    }

    #[test]
    fn hub_values_override_the_file_and_absent_keys_keep_it() {
        let base = base_config();
        let (merged, applied) = merge(
            base.clone(),
            &json!({ "firefox": { "exclude_hosts": ["example.com"] } }),
            home(),
        )
        .expect("the merge applies");
        assert_eq!(
            applied,
            Applied {
                firefox: true,
                folders: false
            }
        );
        assert_eq!(merged.firefox.exclude_hosts, ["example.com"]);
        // Absent keys keep the file's value.
        assert_eq!(merged.firefox.keep_query, base.firefox.keep_query);
        assert_eq!(merged.firefox.enabled, base.firefox.enabled);
        // root and profile are never touched by a merge.
        assert_eq!(merged.firefox.root, base.firefox.root);
        assert_eq!(merged.firefox.profile, base.firefox.profile);
        // The folders member was not sent: untouched.
        assert_eq!(merged.folders, base.folders);
        // The machine-local keys are untouched.
        assert_eq!(merged.hub, base.hub);
        assert_eq!(merged.token, base.token);
    }

    #[test]
    fn the_hub_can_turn_folders_on_with_paths() {
        let base = base_config();
        let (merged, applied) = merge(
            base.clone(),
            &json!({ "folders": { "enabled": true, "paths": ["~/Documents", "/srv/docs"] } }),
            home(),
        )
        .expect("the merge applies");
        assert_eq!(
            applied,
            Applied {
                firefox: false,
                folders: true
            }
        );
        assert!(merged.folders.enabled);
        // Tilde expands against home; absolute paths pass through.
        assert_eq!(
            merged.folders.paths,
            [
                home().join("Documents"),
                Path::new("/srv/docs").to_path_buf()
            ]
        );
        // Absent folders keys keep the file's (defaults: exclude/extensions defaults).
        assert_eq!(merged.folders.max_files, base.folders.max_files);
        assert_eq!(merged.folders.exclude, base.folders.exclude);
        // Firefox untouched.
        assert_eq!(merged.firefox, base.firefox);
    }

    #[test]
    fn root_and_profile_are_never_taken_from_the_hub() {
        // A body with `root` is refused: the whole answer is invalid.
        let err = merge(
            base_config(),
            &json!({ "firefox": { "root": "/elsewhere" } }),
            home(),
        )
        .expect_err("a machine-local key is refused");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
        // Even a valid key alongside does not save it: the whole answer is ignored.
        let err = merge(
            base_config(),
            &json!({ "firefox": { "root": "/elsewhere", "exclude_hosts": ["example.com"] } }),
            home(),
        )
        .expect_err("the whole answer is ignored");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
        let err = merge(
            base_config(),
            &json!({ "firefox": { "profile": "other" } }),
            home(),
        )
        .expect_err("profile is machine-local too");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
    }

    #[test]
    fn an_unknown_top_level_key_invalidates_the_answer() {
        for body in [
            json!({ "hub": "http://elsewhere" }),
            json!({ "token": "file:/x" }),
            json!({ "firefox": { "exclude_hosts": ["example.com"] }, "extra": 1 }),
        ] {
            let err = merge(base_config(), &body, home()).expect_err("an unknown key is refused");
            assert!(matches!(err, Reason::Invalid), "{body} -> {err:?}");
        }
    }

    #[test]
    fn folders_enabled_without_paths_is_invalid() {
        // The file has no paths (folders absent); the hub says enabled and sends
        // no paths: the combined check refuses the answer.
        let err = merge(
            base_config(),
            &json!({ "folders": { "enabled": true } }),
            home(),
        )
        .expect_err("enabled without paths is invalid");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
        // An empty path entry is refused too.
        let err = merge(
            base_config(),
            &json!({ "folders": { "paths": ["ok", " "] } }),
            home(),
        )
        .expect_err("an empty path entry is invalid");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
    }

    #[test]
    fn the_hub_paths_can_complete_a_file_that_enables_folders() {
        // A file with `enabled = true` and no paths is refused by the file parser,
        // so the file has paths; the hub replaces them.
        let base = config::from_str(
            "hub = \"https://letopis.lan\"\ntoken = \"file:~/collect.token\"\n[folders]\nenabled = true\npaths = [\"~/notes\"]\n",
            home(),
        )
        .expect("the folders config is valid");
        let (merged, applied) = merge(
            base.clone(),
            &json!({ "folders": { "paths": ["~/Documents", "~/archive"] } }),
            home(),
        )
        .expect("the merge applies");
        assert_eq!(
            applied,
            Applied {
                firefox: false,
                folders: true
            }
        );
        assert!(merged.folders.enabled);
        assert_eq!(
            merged.folders.paths,
            [home().join("Documents"), home().join("archive")]
        );
    }

    #[test]
    fn max_files_zero_is_invalid() {
        let err = merge(
            base_config(),
            &json!({ "folders": { "max_files": 0 } }),
            home(),
        )
        .expect_err("max_files 0 is invalid");
        assert!(matches!(err, Reason::Invalid), "{err:?}");
    }

    #[test]
    fn an_empty_body_changes_nothing() {
        let base = base_config();
        let (merged, applied) = merge(base.clone(), &json!({}), home()).expect("the merge applies");
        assert_eq!(
            applied,
            Applied {
                firefox: false,
                folders: false
            }
        );
        assert_eq!(merged, base);
    }

    #[test]
    fn a_body_of_the_wrong_shape_is_invalid() {
        for body in [json!([]), json!({ "firefox": 1 }), json!("text")] {
            let err = merge(base_config(), &body, home()).expect_err("a wrong shape is refused");
            assert!(matches!(err, Reason::Invalid), "{body} -> {err:?}");
        }
    }

    #[test]
    fn the_stop_decision_is_a_truth_table() {
        // Every (settings, dry_run) cell: a hard failure stops a real run only;
        // Disabled and NoSection never stop; a dry run never stops.
        let table = [
            (
                Settings::Remote(Applied {
                    firefox: true,
                    folders: true,
                }),
                false,
                false,
            ),
            (
                Settings::Remote(Applied {
                    firefox: true,
                    folders: true,
                }),
                true,
                false,
            ),
            (
                Settings::Remote(Applied {
                    firefox: false,
                    folders: false,
                }),
                false,
                false,
            ),
            (Settings::Local(Reason::Disabled), false, false),
            (Settings::Local(Reason::Disabled), true, false),
            (Settings::Local(Reason::NoSection), false, false),
            (Settings::Local(Reason::NoSection), true, false),
            (Settings::Local(Reason::Unreachable(None)), false, true),
            (Settings::Local(Reason::Unreachable(None)), true, false),
            (Settings::Local(Reason::Rejected), false, true),
            (Settings::Local(Reason::Rejected), true, false),
            (Settings::Local(Reason::Invalid), false, true),
            (Settings::Local(Reason::Invalid), true, false),
        ];
        for (settings, dry_run, expected) in table {
            assert_eq!(
                stops(&settings, dry_run),
                expected,
                "{settings:?} with dry_run {dry_run}"
            );
        }
    }
}
