//! The optional `[collector.<client>]` section: what the desktop collector may
//! override for one API client — its Firefox and folders settings. Every key is optional:
//! an absent key leaves the decision to the collector's own file. The Firefox `root` and
//! `profile` are machine-local and stay in the collector's file, so they are not hub
//! settings. A bad value is refused here when it is written, with a path in the message and
//! never a value from the file.

use std::collections::BTreeMap;

use toml::{Table, Value};

use crate::ConfigError;

/// One `[collector.<client>]` entry: the settings the collector may override.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CollectorClient {
    /// The `[collector.<client>.firefox]` member; `None` means the collector's own file
    /// decides the whole source.
    pub firefox: Option<CollectorFirefox>,
    /// The `[collector.<client>.folders]` member; `None` as above.
    pub folders: Option<CollectorFolders>,
}

/// The `[collector]` section; absent means no clients.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Collector {
    /// The `[collector.<client>]` entries, by client name.
    pub clients: BTreeMap<String, CollectorClient>,
}

/// The `[collector.<client>.firefox]` member; every key optional.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CollectorFirefox {
    /// Whether the Firefox source runs.
    pub enabled: Option<bool>,
    /// Hosts whose visits are skipped.
    pub exclude_hosts: Option<Vec<String>>,
    /// Whether the query string and fragment are kept in `location`.
    pub keep_query: Option<bool>,
}

/// The `[collector.<client>.folders]` member; every key optional.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CollectorFolders {
    /// Whether the folders source runs.
    pub enabled: Option<bool>,
    /// The roots to walk. `~` is the collector's business (it expands against its own
    /// `$HOME`); the hub keeps the text.
    pub paths: Option<Vec<String>>,
    /// Directory names skipped anywhere.
    pub exclude: Option<Vec<String>>,
    /// The most files one walk takes.
    pub max_files: Option<u64>,
    /// Whether symlinks are followed.
    pub follow_symlinks: Option<bool>,
    /// Extensions whose beginning text is sent.
    pub text_extensions: Option<Vec<String>>,
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}

/// The same rule as `ApiClient::validate_name`: 1-40 characters of `[a-z0-9-]`, a leading
/// `-` allowed (the config crate may not depend on core, so this repeats the check).
fn name_ok(name: &str) -> bool {
    let count = name.chars().count();
    (1..=40).contains(&count)
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Builds the typed section from the raw `[collector]` table.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the path of a bad client name, a wrong type, an unknown
/// key, or a `folders` member that enables the source without paths.
pub(crate) fn build_collector(table: Option<&Value>) -> Result<Collector, ConfigError> {
    let Some(value) = table else {
        return Ok(Collector::default());
    };
    let Some(table) = value.as_table() else {
        return Err(invalid("collector", "must be a table"));
    };
    let mut clients = BTreeMap::new();
    for (key, value) in table {
        let path = format!("collector.{key}");
        if !name_ok(key) {
            return Err(invalid(
                path,
                "a client name is 1-40 characters of a-z, 0-9 and '-'",
            ));
        }
        let Some(entry) = value.as_table() else {
            return Err(invalid(path, "must be a table with firefox and folders"));
        };
        clients.insert(key.clone(), build_client(&path, entry)?);
    }
    Ok(Collector { clients })
}

fn build_client(path: &str, table: &Table) -> Result<CollectorClient, ConfigError> {
    let mut client = CollectorClient::default();
    for (key, value) in table {
        let path = format!("{path}.{key}");
        match (key.as_str(), value) {
            ("firefox", Value::Table(inner)) => client.firefox = Some(build_firefox(&path, inner)?),
            ("folders", Value::Table(inner)) => client.folders = Some(build_folders(&path, inner)?),
            ("firefox", _) | ("folders", _) => return Err(invalid(path, "must be a table")),
            _ => return Err(invalid(path, "unknown key")),
        }
    }
    Ok(client)
}

fn build_firefox(path: &str, table: &Table) -> Result<CollectorFirefox, ConfigError> {
    let mut firefox = CollectorFirefox::default();
    for (key, value) in table {
        let path = format!("{path}.{key}");
        match key.as_str() {
            "enabled" => firefox.enabled = Some(boolean(&path, value)?),
            "exclude_hosts" => firefox.exclude_hosts = Some(string_list(&path, value)?),
            "keep_query" => firefox.keep_query = Some(boolean(&path, value)?),
            _ => return Err(invalid(path, "unknown key")),
        }
    }
    Ok(firefox)
}

fn build_folders(path: &str, table: &Table) -> Result<CollectorFolders, ConfigError> {
    let mut folders = CollectorFolders::default();
    for (key, value) in table {
        let path = format!("{path}.{key}");
        match key.as_str() {
            "enabled" => folders.enabled = Some(boolean(&path, value)?),
            "paths" => folders.paths = Some(string_list(&path, value)?),
            "exclude" => folders.exclude = Some(string_list(&path, value)?),
            "max_files" => folders.max_files = Some(max_files(&path, value)?),
            "follow_symlinks" => folders.follow_symlinks = Some(boolean(&path, value)?),
            "text_extensions" => folders.text_extensions = Some(string_list(&path, value)?),
            _ => return Err(invalid(path, "unknown key")),
        }
    }
    // An enabled folders source needs paths in the same section; the collector's merge
    // repeats the check against its own file.
    if folders.enabled == Some(true)
        && folders
            .paths
            .as_deref()
            .is_none_or(|paths| paths.is_empty())
    {
        return Err(invalid(
            format!("{path}.paths"),
            "enabling folders needs a non-empty paths list here",
        ));
    }
    Ok(folders)
}

/// A boolean key, at its path when it is not one.
fn boolean(path: &str, value: &Value) -> Result<bool, ConfigError> {
    match value {
        Value::Boolean(flag) => Ok(*flag),
        _ => Err(invalid(path, "must be true or false")),
    }
}

/// A list of non-empty strings, at its path otherwise. The message names no entry.
fn string_list(path: &str, value: &Value) -> Result<Vec<String>, ConfigError> {
    let items = value
        .as_array()
        .filter(|items| {
            items
                .iter()
                .all(|item| item.as_str().is_some_and(|text| !text.is_empty()))
        })
        .ok_or_else(|| invalid(path, "must be a list of non-empty strings"))?;
    Ok(items
        .iter()
        .filter_map(|item| item.as_str())
        .map(str::to_string)
        .collect())
}

/// The file-count limit: an integer of at least 1.
fn max_files(path: &str, value: &Value) -> Result<u64, ConfigError> {
    let count = value
        .as_integer()
        .filter(|count| *count >= 1)
        .ok_or_else(|| invalid(path, "must be an integer of at least 1"))?;
    Ok(count as u64)
}
