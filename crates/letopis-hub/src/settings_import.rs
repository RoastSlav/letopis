//! `letopis settings import`: the config file's sections, stored once.

use letopis_config::{check_overlay, split_bootstrap};
use serde_json::Value;
use toml::Table;

use crate::error::HubError;
use crate::settings_ops::{SettingsCtx, file_table, short, stored, validate};
use crate::settings_path::toml_to_json;

/// `letopis settings import [--dry-run]`: stores each non-bootstrap file section that has no
/// database row. Sections holding a literal secret are skipped with a hint.
///
/// # Errors
///
/// [`HubError::Config`] when the file is not TOML; [`HubError::Database`] on store failure.
pub async fn import(ctx: &SettingsCtx<'_>, dry_run: bool, by: &str) -> Result<String, HubError> {
    let (_, rest) = split_bootstrap(&file_table(ctx)?);
    let db = stored(ctx).await?;
    // Decide every section first; nothing is written until the whole result validates.
    let mut notes: Vec<Result<String, (String, Value)>> = Vec::new();
    let mut planned = db.clone();
    for (name, value) in &rest {
        if db.contains_key(name) {
            notes.push(Ok(format!("skipped {name}: already in the database\n")));
            continue;
        }
        let one = Table::from_iter([(name.clone(), value.clone())]);
        if let Err(err) = check_overlay(&one) {
            let hint = match err {
                letopis_config::ConfigError::LiteralSecret { path } => format!(
                    "{path} holds a literal secret; move it with 'letopis secret set' and a secret: reference first"
                ),
                other => other.to_string(),
            };
            notes.push(Ok(format!("skipped {name}: {hint}\n")));
            continue;
        }
        match toml_to_json(value) {
            Some(Value::Object(map)) if map.is_empty() => {
                notes.push(Ok(format!("skipped {name}: nothing in it\n")));
            }
            Some(json @ Value::Object(_)) => {
                planned.insert(name.clone(), json.clone());
                notes.push(Err((name.clone(), json)));
            }
            _ => notes.push(Ok(format!("skipped {name}: not a table of plain values\n"))),
        }
    }
    validate(ctx, &planned).await?;
    // No trust guard here: importing file sections cannot change effective trust.
    let mut out = String::new();
    for note in notes {
        match note {
            Ok(line) => out.push_str(&line),
            Err((name, _)) if dry_run => out.push_str(&format!("would import {name}\n")),
            Err((name, json)) => {
                let change = ctx
                    .store
                    .set_section(&name, Some(json), by, ctx.clock.now())
                    .await?;
                out.push_str(&format!("imported {name} (change {})\n", short(change.id)));
            }
        }
    }
    if out.is_empty() {
        out.push_str("nothing to import\n");
    }
    Ok(out)
}
