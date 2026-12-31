//! The secret commands: `init-key`, `set`, `list`, `rm`. Each returns the finished
//! text; no text ever holds a secret's value.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use letopis_config::SECRET_FIELDS;
use letopis_core::settings::SealedSecret;
use serde_json::Value;

use crate::error::HubError;
use crate::settings_ops::{SettingsCtx, file_table, stored};
use crate::settings_path::toml_to_json;

const KEY_BYTES: usize = 32;

/// `letopis secret init-key <path>`: writes a new master key (32 random bytes as 64 hex
/// characters and a newline) to `path`, readable by its owner only. An existing file is never
/// overwritten. Needs no database.
///
/// # Errors
///
/// [`HubError::Secret`] when the file exists, its directory is missing or it cannot be written.
pub fn init_key(path: &Path) -> Result<String, HubError> {
    let absolute = std::path::absolute(path)
        .map_err(|err| HubError::Secret(format!("bad path {}: {err}", path.display())))?;
    if let Some(parent) = absolute.parent()
        && !parent.is_dir()
    {
        return Err(HubError::Secret(format!(
            "the directory {} does not exist; create it first",
            parent.display()
        )));
    }
    let mut bytes = [0u8; KEY_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|err| HubError::Secret(format!("no random bytes for a key: {err}")))?;
    let line = toml::Value::String(format!("file:{}", absolute.display())).to_string();
    write_new_private(&absolute, |file| {
        file.write_all(format!("{}\n", hex::encode(bytes)).as_bytes())
    })?;
    let shown = absolute.display();
    Ok(format!(
        "wrote the master key to {shown}\nadd this to your config file:\n[secrets]\nmaster_key = {line}\n"
    ))
}

/// Creates `path` (owner-only, never over an existing file) and fills it with `fill`. When
/// `fill` fails the partly written file is removed, so a retry can create it again.
///
/// # Errors
///
/// [`HubError::Secret`] when the file exists, cannot be created or `fill` fails.
pub fn write_new_private(
    path: &Path,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), HubError> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists => HubError::Secret(format!(
                "{} already exists; not overwriting it",
                path.display()
            )),
            _ => HubError::Secret(format!("cannot write {}: {err}", path.display())),
        })?;
    if let Err(err) = fill(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(HubError::Secret(format!(
            "cannot write {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

/// `letopis secret set <name>` with the value already read: seals it with the master key and
/// stores it. Prints the name only.
///
/// # Errors
///
/// [`HubError::Secret`] for a bad name, an empty value or no master key;
/// [`HubError::Database`] on store failure.
pub async fn set(ctx: &SettingsCtx<'_>, name: &str, value: &str) -> Result<String, HubError> {
    SealedSecret::valid_name(name).map_err(|err| HubError::Secret(err.to_string()))?;
    if value.is_empty() {
        return Err(HubError::Secret("the value is empty".to_string()));
    }
    let key = require_key(ctx)?;
    let sealed = key.seal(name, value, ctx.clock.now())?;
    ctx.store.put_secret(&sealed).await?;
    Ok(format!("stored secret {name}\n"))
}

/// The master key, or the error that says how to make one.
///
/// # Errors
///
/// [`HubError::Secret`] when the bootstrap names no key.
pub fn require_key<'a>(
    ctx: &SettingsCtx<'a>,
) -> Result<&'a crate::secret_box::MasterKey, HubError> {
    ctx.key.ok_or_else(|| {
        HubError::Secret(
            "no master key: run 'letopis secret init-key <path>' and add the printed [secrets] lines to the config file"
                .to_string(),
        )
    })
}

/// `letopis secret list`: `<name>  updated <at>`, never a value or a length.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn list(ctx: &SettingsCtx<'_>) -> Result<String, HubError> {
    let all = ctx.store.secrets().await?;
    if all.is_empty() {
        return Ok("no secrets stored\n".to_string());
    }
    Ok(all
        .iter()
        .map(|s| {
            format!(
                "{}  updated {}\n",
                s.name,
                s.updated_at.strftime("%Y-%m-%d %H:%M:%SZ")
            )
        })
        .collect())
}

/// `letopis secret rm <name> [--force]`: refuses while the file or the stored settings hold a
/// `secret:<name>` reference in a secret field, unless `force`. Works on the raw tables, so a
/// section that no longer validates does not block it.
///
/// # Errors
///
/// [`HubError::Secret`] naming the paths that still use the secret;
/// [`HubError::Database`] on store failure.
pub async fn rm(ctx: &SettingsCtx<'_>, name: &str, force: bool) -> Result<String, HubError> {
    let wanted = format!("secret:{name}");
    let mut uses = Vec::new();
    let file = lenient_json(&toml::Value::Table(file_table(ctx)?));
    let overlay = Value::Object(stored(ctx).await?);
    for (label, root) in [("config file", &file), ("stored settings", &overlay)] {
        for field in SECRET_FIELDS {
            let segments: Vec<&str> = field.split('.').collect();
            find_refs(root, &segments, String::new(), &wanted, &mut |path| {
                uses.push(format!("{path} ({label})"));
            });
        }
    }
    if !uses.is_empty() && !force {
        return Err(HubError::Secret(format!(
            "secret {name} is still used by {}; change those first or pass --force",
            uses.join(", ")
        )));
    }
    Ok(if ctx.store.delete_secret(name).await? {
        format!("removed secret {name}\n")
    } else {
        format!("no secret named {name}\n")
    })
}

/// Calls `found` with the dotted path of each value at `segments` (`*` is one segment) that
/// equals `wanted`.
fn find_refs(
    node: &Value,
    segments: &[&str],
    prefix: String,
    wanted: &str,
    found: &mut dyn FnMut(&str),
) {
    let (Some((first, rest)), Value::Object(map)) = (segments.split_first(), node) else {
        return;
    };
    for (key, value) in map {
        if *first != "*" && key != first {
            continue;
        }
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if rest.is_empty() {
            if value.as_str() == Some(wanted) {
                found(&path);
            }
        } else {
            find_refs(value, rest, path, wanted, found);
        }
    }
}

/// A TOML value as JSON where a datetime or odd float becomes null, so the walk never fails.
fn lenient_json(value: &toml::Value) -> Value {
    toml_to_json(value).unwrap_or_else(|| match value {
        toml::Value::Array(items) => Value::Array(items.iter().map(lenient_json).collect()),
        toml::Value::Table(table) => Value::Object(
            table
                .iter()
                .map(|(key, item)| (key.clone(), lenient_json(item)))
                .collect(),
        ),
        _ => Value::Null,
    })
}
