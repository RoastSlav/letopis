//! Which keys may never live in the database (bootstrap) and which fields are secrets that
//! the database may only reference.

use toml::{Table, Value};

use crate::ConfigError;

/// Keys the hub needs before it can reach the database; they live in the file only. A name
/// without a dot is a whole section.
pub const BOOTSTRAP_KEYS: [&str; 7] = [
    "database",
    "secrets",
    "general.data_dir",
    "vault.dir",
    "api.listen",
    "web.listen",
    "plugins.dir",
];

/// Fields that hold a secret, by exact dotted path; `*` stands for exactly one segment. The
/// database may hold only a reference in them.
pub const SECRET_FIELDS: [&str; 9] = [
    "database.url",
    "discord.token",
    "telegram.token",
    "ntfy.topic",
    "ntfy.token",
    "speech.api_key",
    "embeddings.api_key",
    "providers.*.api_key",
    "search.api_key",
];

/// The reference forms a secret field may hold.
const REF_PREFIXES: [&str; 3] = ["env:", "file:", "secret:"];

/// Whether `value` is a reference: a known prefix followed by at least one character.
pub fn is_reference(value: &str) -> bool {
    REF_PREFIXES.iter().any(|prefix| {
        value
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// Checks a database overlay before it is used.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the path when the overlay holds a bootstrap key, a
/// non-string value or a non-table where a table must be in a secret field's path;
/// [`ConfigError::LiteralSecret`] when a secret field holds a literal instead of a reference.
pub fn check_overlay(overlay: &Table) -> Result<(), ConfigError> {
    for key in BOOTSTRAP_KEYS {
        let segments: Vec<&str> = key.split('.').collect();
        if !find(overlay, &segments, String::new())?.is_empty() {
            return Err(ConfigError::Invalid {
                path: key.to_string(),
                message: "is a bootstrap key and may only be set in the config file".to_string(),
            });
        }
    }
    for field in SECRET_FIELDS {
        let segments: Vec<&str> = field.split('.').collect();
        for (path, value) in find(overlay, &segments, String::new())? {
            let Value::String(text) = value else {
                return Err(ConfigError::Invalid {
                    path,
                    message: "a secret field must be a string reference".to_string(),
                });
            };
            if !is_reference(text) {
                return Err(ConfigError::LiteralSecret { path });
            }
        }
    }
    Ok(())
}

/// Every value in `table` at `segments` (`*` matches each key), with its dotted path. A
/// non-table found where the path must continue is an error naming it.
fn find<'a>(
    table: &'a Table,
    segments: &[&str],
    prefix: String,
) -> Result<Vec<(String, &'a Value)>, ConfigError> {
    let Some((first, rest)) = segments.split_first() else {
        return Ok(Vec::new());
    };
    let join = |key: &str| {
        if prefix.is_empty() {
            key.to_string()
        } else {
            format!("{prefix}.{key}")
        }
    };
    let mut found = Vec::new();
    for (key, value) in table {
        if *first != "*" && key != first {
            continue;
        }
        let path = join(key);
        if rest.is_empty() {
            found.push((path, value));
            continue;
        }
        match value {
            Value::Table(inner) => found.extend(find(inner, rest, path)?),
            _ => {
                return Err(ConfigError::Invalid {
                    path,
                    message: "must be a table".to_string(),
                });
            }
        }
    }
    Ok(found)
}

/// Splits a file table into the bootstrap keys and everything else.
pub fn split_bootstrap(file: &Table) -> (Table, Table) {
    let mut bootstrap = Table::new();
    let mut rest = file.clone();
    for key in BOOTSTRAP_KEYS {
        match key.split_once('.') {
            None => {
                if let Some(section) = rest.remove(key) {
                    bootstrap.insert(key.to_string(), section);
                }
            }
            Some((section, name)) => {
                let moved = rest
                    .get_mut(section)
                    .and_then(Value::as_table_mut)
                    .and_then(|inner| inner.remove(name));
                // An emptied section would build as a present-but-empty table; drop it.
                if rest
                    .get(section)
                    .and_then(Value::as_table)
                    .is_some_and(Table::is_empty)
                {
                    rest.remove(section);
                }
                if let Some(value) = moved {
                    let entry = bootstrap
                        .entry(section.to_string())
                        .or_insert_with(|| Value::Table(Table::new()));
                    if let Some(inner) = entry.as_table_mut() {
                        inner.insert(name.to_string(), value);
                    }
                }
            }
        }
    }
    (bootstrap, rest)
}

/// Refuses a `secret:` reference in a bootstrap key: the secrets live in the database, which
/// the bootstrap is needed to reach.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the first bootstrap key that holds one.
pub(crate) fn refuse_secret_refs(table: &Table) -> Result<(), ConfigError> {
    for key in BOOTSTRAP_KEYS {
        let segments: Vec<&str> = key.split('.').collect();
        for (path, value) in find(table, &segments, String::new())? {
            let strings: Vec<(String, &Value)> = match value {
                Value::Table(inner) => inner
                    .iter()
                    .map(|(name, item)| (format!("{path}.{name}"), item))
                    .collect(),
                other => vec![(path, other)],
            };
            for (path, item) in strings {
                if item
                    .as_str()
                    .is_some_and(|text| text.starts_with("secret:"))
                {
                    return Err(ConfigError::Invalid {
                        path,
                        message: "secret: refs are not allowed in bootstrap keys".to_string(),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_reference;

    #[test]
    fn a_reference_is_a_known_prefix_with_something_after_it() {
        assert!(is_reference("secret:discord_token"));
        assert!(is_reference("env:X") && is_reference("file:/k"));
        assert!(!is_reference("secret:") && !is_reference("sk-literal"));
    }
}
