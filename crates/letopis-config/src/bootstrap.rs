//! The bootstrap: the two keys the hub needs before it can reach the database, read from
//! the file alone. Everything else in the file may be broken without stopping this.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use toml::{Table, Value};

use crate::env::apply_overrides;
use crate::fields::refuse_secret_refs;
use crate::secret::{Refs, resolve};
use crate::{ConfigError, ResolveMode, Secret, SecretValues};

/// What the hub reads first: where the database is and, optionally, where the master key
/// for the stored secrets comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct Bootstrap {
    /// `[database] url`, resolved.
    pub database_url: Secret,
    /// `[secrets] master_key`, resolved; `None` when the file has no `[secrets]` section.
    pub master_key: Option<Secret>,
}

/// Reads the bootstrap from a file, with the process environment.
///
/// # Errors
///
/// [`ConfigError::Read`] when the file cannot be read; [`ConfigError::Invalid`] when the two
/// bootstrap sections are wrong.
pub fn load_bootstrap(path: &Path) -> Result<Bootstrap, ConfigError> {
    let text = fs::read_to_string(path).map_err(|err| ConfigError::Read {
        path: path.display().to_string(),
        message: err.to_string(),
    })?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    load_bootstrap_str(&text, &env)
}

/// The same as [`load_bootstrap`], from text and an explicit environment. Only `[database]`
/// and `[secrets]` are looked at; both resolve through `env:`, `file:` or a literal, never
/// `secret:`.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when the text is not TOML, `[database] url` is missing, either
/// section has an unknown key, or a reference cannot be resolved.
pub fn load_bootstrap_str(
    text: &str,
    env: &BTreeMap<String, String>,
) -> Result<Bootstrap, ConfigError> {
    let mut table: Table = crate::toml_text::parse_table(text)?;
    apply_overrides(&mut table, env);
    refuse_secret_refs(&table)?;
    let secrets = SecretValues::new();
    let refs = Refs::new(env, &secrets, ResolveMode::Strict);

    let database = section(&table, "database", &["url"])?.ok_or_else(|| ConfigError::Invalid {
        path: "database".to_string(),
        message: "missing section [database]".to_string(),
    })?;
    let url = string(database, "database", "url")?.ok_or_else(|| ConfigError::Invalid {
        path: "database.url".to_string(),
        message: "missing key url".to_string(),
    })?;
    let database_url = resolve("database.url", url, &refs)?;

    let master_key = match section(&table, "secrets", &["master_key"])? {
        None => None,
        Some(secrets_section) => string(secrets_section, "secrets", "master_key")?
            .map(|key| resolve("secrets.master_key", key, &refs))
            .transpose()?,
    };
    Ok(Bootstrap {
        database_url,
        master_key,
    })
}

/// The table `name`, when present, after checking it has only the `allowed` keys.
fn section<'a>(
    table: &'a Table,
    name: &str,
    allowed: &[&str],
) -> Result<Option<&'a Table>, ConfigError> {
    let Some(value) = table.get(name) else {
        return Ok(None);
    };
    let Some(inner) = value.as_table() else {
        return Err(ConfigError::Invalid {
            path: name.to_string(),
            message: "must be a table".to_string(),
        });
    };
    if let Some(unknown) = inner.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(ConfigError::Invalid {
            path: format!("{name}.{unknown}"),
            message: format!("unknown key (allowed: {})", allowed.join(", ")),
        });
    }
    Ok(Some(inner))
}

/// The string at `key` in `section`, when present.
fn string<'a>(section: &'a Table, name: &str, key: &str) -> Result<Option<&'a str>, ConfigError> {
    match section.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(ConfigError::Invalid {
            path: format!("{name}.{key}"),
            message: "must be a string".to_string(),
        }),
    }
}
