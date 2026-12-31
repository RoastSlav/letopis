//! Finding the Firefox root and profile: `installs.ini` (any section's `Default=`),
//! then `profiles.ini` `[Install*] Default=`, then the `Default=1` profile's `Path`.

use std::path::{Path, PathBuf};

use super::{FirefoxError, Source};

/// Resolves the root and profile: `root_override`, else `~/.config/mozilla/firefox`,
/// else `~/.mozilla/firefox`. Profile: `profile_override`, else `installs.ini` (any
/// section's `Default=`), else `profiles.ini` `[Install<hash>] Default=`, else the
/// `Default=1` profile's `Path` (`IsRelative=0` → absolute).
///
/// # Errors
///
/// [`FirefoxError::NoRoot`] when no root exists, [`FirefoxError::ProfileMissing`] when
/// the resolved profile directory is missing, [`FirefoxError::NoProfile`] when nothing
/// names a profile.
pub fn resolve(
    root_override: Option<&Path>,
    profile_override: Option<&str>,
    home: &Path,
) -> Result<Source, FirefoxError> {
    let mut checked: Vec<String> = Vec::new();
    let mut root = None;
    if let Some(path) = root_override {
        checked.push(path.display().to_string());
        if path.is_dir() {
            root = Some(path.to_path_buf());
        }
    }
    if root.is_none() {
        for candidate in [
            home.join(".config/mozilla/firefox"),
            home.join(".mozilla/firefox"),
        ] {
            checked.push(candidate.display().to_string());
            if candidate.is_dir() {
                root = Some(candidate);
                break;
            }
        }
    }
    let root = root.ok_or(FirefoxError::NoRoot { checked })?;
    resolve_profile(&root, profile_override)
}

/// The profile named by the first available source: `installs.ini` (any section's
/// `Default=`), then `profiles.ini` `[Install*] Default=`, then the `Default=1`
/// profile's `Path` (`IsRelative=0` → absolute).
fn resolve_profile(root: &Path, forced: Option<&str>) -> Result<Source, FirefoxError> {
    if let Some(name) = forced {
        return under_root(root, name);
    }
    let installs = read_ini(&root.join("installs.ini"));
    let installed = installs.iter().find_map(|(_, entries)| {
        entries
            .iter()
            .find(|(key, _)| key == "Default")
            .map(|(_, value)| value.clone())
    });
    if let Some(dir) = installed.filter(|dir| !dir.is_empty()) {
        return under_root(root, &dir);
    }
    let profiles = read_ini(&root.join("profiles.ini"));
    let from_install = profiles
        .iter()
        .find(|(name, _)| name.starts_with("Install"));
    if let Some((_, entries)) = from_install {
        let dir = entries
            .iter()
            .find(|(key, _)| key == "Default")
            .map(|(_, value)| value);
        if let Some(dir) = dir.filter(|dir| !dir.is_empty()) {
            return under_root(root, dir);
        }
    }
    for (_, entries) in &profiles {
        let is_default = entries
            .iter()
            .any(|(key, value)| key == "Default" && value == "1");
        if !is_default {
            continue;
        }
        let Some(path) = entries
            .iter()
            .find(|(key, _)| key == "Path")
            .map(|(_, value)| value)
        else {
            return Err(FirefoxError::NoProfile {
                root: root.to_path_buf(),
            });
        };
        let absolute = entries
            .iter()
            .any(|(key, value)| key == "IsRelative" && value == "0");
        let dir = if absolute {
            PathBuf::from(path.as_str())
        } else {
            root.join(path)
        };
        if !dir.is_dir() {
            return Err(FirefoxError::ProfileMissing {
                profile: path.clone(),
                root: root.to_path_buf(),
            });
        }
        return Ok(source_from(root, &dir));
    }
    Err(FirefoxError::NoProfile {
        root: root.to_path_buf(),
    })
}

/// The profile directory must exist under the root.
fn under_root(root: &Path, name: &str) -> Result<Source, FirefoxError> {
    let dir = root.join(name);
    if dir.is_dir() {
        Ok(source_from(root, &dir))
    } else {
        Err(FirefoxError::ProfileMissing {
            profile: name.to_string(),
            root: root.to_path_buf(),
        })
    }
}

/// Builds a [`Source`] from a profile directory; the key's profile part is its name.
fn source_from(root: &Path, dir: &Path) -> Source {
    let profile = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    Source {
        root: root.to_path_buf(),
        profile_dir: dir.to_path_buf(),
        profile,
    }
}

/// Reads an INI file; a missing or unreadable file is an empty list (Firefox writes
/// neither file in some installs, and a missing one simply rules out that source).
fn read_ini(path: &Path) -> Vec<(String, Vec<(String, String)>)> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_ini(&text),
        Err(_) => Vec::new(),
    }
}

/// A tiny INI parser for Firefox's installs.ini/profiles.ini: `[section]` headers,
/// `key = value` lines, `#`/`;` comments. Lines before any section are ignored.
fn parse_ini(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            sections.push((rest.trim().to_string(), Vec::new()));
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=')
            && let Some((_, entries)) = sections.last_mut()
        {
            entries.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::firefox::FirefoxError;

    #[test]
    fn installs_ini_wins_over_default_flag() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(
            root.path().join("installs.ini"),
            "[4F96D1932A9F858E]\nDefault=alpha\n",
        )
        .expect("write installs.ini");
        std::fs::write(
            root.path().join("profiles.ini"),
            "[Profile0]\nPath=beta\nIsRelative=1\nDefault=1\n",
        )
        .expect("write profiles.ini");
        std::fs::create_dir_all(root.path().join("alpha")).expect("alpha");
        std::fs::create_dir_all(root.path().join("beta")).expect("beta");
        let source = resolve(Some(root.path()), None, Path::new("/no-home")).expect("resolve");
        assert_eq!(source.profile, "alpha");
    }

    #[test]
    fn install_section_wins_over_default_flag() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(
            root.path().join("profiles.ini"),
            "[InstallA1B2C3]\nDefault=gamma\n\n[Profile0]\nPath=delta\nIsRelative=1\nDefault=1\n",
        )
        .expect("write profiles.ini");
        std::fs::create_dir_all(root.path().join("gamma")).expect("gamma");
        std::fs::create_dir_all(root.path().join("delta")).expect("delta");
        let source = resolve(Some(root.path()), None, Path::new("/no-home")).expect("resolve");
        assert_eq!(source.profile, "gamma");
    }

    #[test]
    fn default_flag_used_without_installs() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(
            root.path().join("profiles.ini"),
            "[Profile0]\nPath=alpha\nIsRelative=1\nDefault=1\n\n[Profile1]\nPath=beta\nIsRelative=1\n",
        )
        .expect("write profiles.ini");
        std::fs::create_dir_all(root.path().join("alpha")).expect("alpha");
        std::fs::create_dir_all(root.path().join("beta")).expect("beta");
        let source = resolve(Some(root.path()), None, Path::new("/no-home")).expect("resolve");
        assert_eq!(source.profile, "alpha");
    }

    #[test]
    fn absolute_profile_path_is_used_as_given() {
        let root = tempfile::tempdir().expect("root");
        let abs = root.path().join("elsewhere").join("prof");
        std::fs::create_dir_all(&abs).expect("absolute profile");
        std::fs::write(
            root.path().join("profiles.ini"),
            format!(
                "[Profile0]\nPath={}\nIsRelative=0\nDefault=1\n",
                abs.display()
            ),
        )
        .expect("write profiles.ini");
        let source = resolve(Some(root.path()), None, Path::new("/no-home")).expect("resolve");
        assert_eq!(source.profile, "prof");
        assert_eq!(source.profile_dir, abs);
    }

    #[test]
    fn forced_profile_wins_over_both_files() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(
            root.path().join("installs.ini"),
            "[4F96D1932A9F858E]\nDefault=alpha\n",
        )
        .expect("write installs.ini");
        std::fs::create_dir_all(root.path().join("alpha")).expect("alpha");
        std::fs::create_dir_all(root.path().join("beta")).expect("beta");
        let source =
            resolve(Some(root.path()), Some("beta"), Path::new("/no-home")).expect("resolve");
        assert_eq!(source.profile, "beta");
    }

    #[test]
    fn missing_root_and_missing_profile_are_errors() {
        let err = resolve(None, None, Path::new("/no-such-home")).expect_err("no root");
        assert!(matches!(err, FirefoxError::NoRoot { .. }));
        let root = tempfile::tempdir().expect("root");
        std::fs::write(
            root.path().join("installs.ini"),
            "[4F96D1932A9F858E]\nDefault=gone\n",
        )
        .expect("write installs.ini");
        let err =
            resolve(Some(root.path()), None, Path::new("/no-home")).expect_err("profile gone");
        assert!(matches!(err, FirefoxError::ProfileMissing { .. }));
    }
}
