//! Config layers: the file, a database overlay (a plain TOML table) and the environment,
//! merged in that order of precedence (env > database > file) before the usual build and
//! validation.

use std::collections::BTreeMap;

use toml::{Table, Value};

use crate::env::apply_overrides;
use crate::fields::refuse_secret_refs;
use crate::load::finish;
use crate::secret::Refs;
use crate::{Config, ConfigError, ResolveMode, SecretValues};

/// Deep-merges `overlay` into `base`: tables merge key by key, recursively; any other value
/// (arrays included) replaces what `base` had.
pub fn merge_overlay(base: &mut Table, overlay: &Table) {
    for (key, value) in overlay {
        match (base.get_mut(key), value) {
            (Some(Value::Table(inner)), Value::Table(extra)) => merge_overlay(inner, extra),
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The file text with the overlay merged in and the environment overrides applied; secret
/// references are left as they are.
///
/// # Errors
///
/// [`ConfigError::Invalid`] (path `<file>`) when the file text is not TOML.
pub fn layered_table(
    file_text: &str,
    overlay: &Table,
    env: &BTreeMap<String, String>,
) -> Result<Table, ConfigError> {
    let mut table: Table = crate::toml_text::parse_table(file_text)?;
    merge_overlay(&mut table, overlay);
    apply_overrides(&mut table, env);
    Ok(table)
}

/// Builds the validated [`Config`] from the file, a database overlay and the environment
/// (env > overlay > file). `secrets` answers `secret:NAME` references; `mode` says what an
/// unresolvable reference does. It does not call `check_overlay`: callers do, first.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when the merged configuration is malformed or fails validation.
pub fn load_layered(
    file_text: &str,
    overlay: &Table,
    env: &BTreeMap<String, String>,
    secrets: &SecretValues,
    mode: ResolveMode,
) -> Result<Config, ConfigError> {
    let table = layered_table(file_text, overlay, env)?;
    refuse_secret_refs(&table)?;
    finish(&table, &Refs::new(env, secrets, mode))
}
