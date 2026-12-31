//! Resolved secrets: references (`env:NAME`, `file:/path`, `secret:NAME`) turned into values
//! that never leak through `Debug`.

use std::collections::BTreeMap;
use std::fmt;

use secrecy::{ExposeSecret, SecretString};

use crate::ConfigError;

/// A resolved secret. `Debug` prints `Secret(***)`; read it with [`Secret::expose`].
#[derive(Clone)]
pub struct Secret(SecretString);

impl Secret {
    /// Wrap a plaintext value as a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(SecretString::new(value.into().into_boxed_str()))
    }

    /// The secret's contents.
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

/// Secrets the database holds, by name, handed to the loader for `secret:NAME` references.
pub type SecretValues = BTreeMap<String, SecretString>;

/// What to do with a reference that cannot be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// An unresolvable reference is an error (hub start).
    Strict,
    /// An unresolvable reference becomes a placeholder so the rest validates (CLI checks,
    /// where the hub's environment and files are absent). Nothing is printed.
    Lenient,
}

/// Everything a reference can be resolved from, plus what to do when it cannot.
pub(crate) struct Refs<'a> {
    env: &'a BTreeMap<String, String>,
    secrets: &'a SecretValues,
    mode: ResolveMode,
}

impl<'a> Refs<'a> {
    pub(crate) fn new(
        env: &'a BTreeMap<String, String>,
        secrets: &'a SecretValues,
        mode: ResolveMode,
    ) -> Self {
        Self { env, secrets, mode }
    }
}

/// Resolve one secret reference for the key at `path`: `"env:NAME"` reads the environment
/// variable `NAME`, `"file:/path"` reads a file (trailing newlines trimmed), anything else is
/// used literally. `"secret:NAME"` (`NAME` is `[a-z0-9_]{1,64}`) reads the database's secrets
/// map. In [`ResolveMode::Lenient`] a reference that cannot be resolved (unset variable,
/// unreadable file, unknown secret) gives a placeholder instead of an error; a malformed
/// secret name is still an error.
///
/// # Errors
///
/// Returns [`ConfigError::Invalid`] when an `env:` variable is missing or a `file:` cannot be
/// read, or a `secret:` name is bad or not in the map (the missing cases only in
/// [`ResolveMode::Strict`]).
pub(crate) fn resolve(path: &str, value: &str, refs: &Refs<'_>) -> Result<Secret, ConfigError> {
    let outcome = if let Some(name) = value.strip_prefix("env:") {
        match refs.env.get(name) {
            Some(resolved) => Ok(Secret::new(resolved.clone())),
            None => Err(ConfigError::Invalid {
                path: path.to_string(),
                message: format!("environment variable {name} is not set"),
            }),
        }
    } else if let Some(name) = value.strip_prefix("secret:") {
        if !valid_secret_name(name) {
            return Err(ConfigError::Invalid {
                path: path.to_string(),
                // The name may hold anything (a secret typed into the wrong key): never
                // shown; the path says where the reference stands.
                message: "secret name is not valid (1 to 64 of a-z, 0-9 and _)".to_string(),
            });
        }
        match refs.secrets.get(name) {
            Some(resolved) => Ok(Secret::new(resolved.expose_secret())),
            None => Err(ConfigError::Invalid {
                path: path.to_string(),
                message: format!("secret {name} is not set"),
            }),
        }
    } else if let Some(file) = value.strip_prefix("file:") {
        match std::fs::read_to_string(file) {
            Ok(contents) => Ok(Secret::new(
                contents.trim_end_matches(['\n', '\r']).to_string(),
            )),
            Err(err) => Err(ConfigError::Invalid {
                path: path.to_string(),
                message: format!("cannot read secret file {file}: {err}"),
            }),
        }
    } else {
        Ok(Secret::new(value))
    };
    match outcome {
        Err(_) if refs.mode == ResolveMode::Lenient => Ok(Secret::new(PLACEHOLDER)),
        other => other,
    }
}

/// Whether `name` is a legal `secret:NAME` name: `[a-z0-9_]{1,64}`.
pub(crate) fn valid_secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Stands in for a reference that could not be resolved in lenient mode.
const PLACEHOLDER: &str = "placeholder";
