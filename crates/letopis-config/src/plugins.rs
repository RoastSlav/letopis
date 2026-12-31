//! The optional `[plugins]` section: where plugins live and which are enabled, with
//! the config table each one is handed.

use std::collections::BTreeMap;
use std::path::PathBuf;

use toml::{Table, Value};

use crate::ConfigError;

/// One `[plugins.<name>]` entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PluginEntry {
    /// Whether the plugin may run (it also has to be approved).
    pub enabled: bool,
    /// The table handed to the plugin as its `config`.
    pub config: Table,
}

/// The `[plugins]` section; absent means no plugins.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plugins {
    /// `[plugins] dir`: the directory with one folder per plugin. A bootstrap key.
    pub dir: Option<PathBuf>,
    /// The `[plugins.<name>]` entries.
    pub entries: BTreeMap<String, PluginEntry>,
}

fn invalid(path: impl Into<String>, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        path: path.into(),
        message: message.into(),
    }
}

/// The same charset a manifest name has: `[a-z0-9-]`, 1-40 characters, starting with a
/// letter or digit.
fn name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 40
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Builds the typed section from the raw `[plugins]` table.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the path of a bad name, a wrong type or an unknown key.
pub(crate) fn build_plugins(table: Option<&Value>) -> Result<Plugins, ConfigError> {
    let Some(value) = table else {
        return Ok(Plugins::default());
    };
    let Some(table) = value.as_table() else {
        return Err(invalid("plugins", "must be a table"));
    };
    let mut plugins = Plugins::default();
    for (key, value) in table {
        if key == "dir" {
            let Some(dir) = value.as_str().filter(|d| !d.is_empty()) else {
                return Err(invalid("plugins.dir", "must be a non-empty string"));
            };
            plugins.dir = Some(PathBuf::from(dir));
            continue;
        }
        let path = format!("plugins.{key}");
        if !name_ok(key) {
            return Err(invalid(
                path,
                "a plugin name is 1-40 characters of a-z, 0-9 and '-'",
            ));
        }
        let Some(entry) = value.as_table() else {
            return Err(invalid(path, "must be a table with enabled and config"));
        };
        plugins
            .entries
            .insert(key.clone(), build_entry(&path, entry)?);
    }
    Ok(plugins)
}

fn build_entry(path: &str, table: &Table) -> Result<PluginEntry, ConfigError> {
    let mut entry = PluginEntry::default();
    for (key, value) in table {
        match (key.as_str(), value) {
            ("enabled", Value::Boolean(b)) => entry.enabled = *b,
            ("config", Value::Table(t)) => entry.config = t.clone(),
            ("enabled", _) => {
                return Err(invalid(format!("{path}.enabled"), "must be true or false"));
            }
            ("config", _) => return Err(invalid(format!("{path}.config"), "must be a table")),
            _ => return Err(invalid(format!("{path}.{key}"), "unknown key")),
        }
    }
    Ok(entry)
}
