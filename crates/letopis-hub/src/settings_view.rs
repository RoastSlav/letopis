//! Reading the settings: `list`, `get`, `sections` and the masking that
//! keeps secrets out of what `get` prints.

use std::collections::{BTreeMap, BTreeSet};

use letopis_config::{BOOTSTRAP_KEYS, SECRET_FIELDS, is_reference, layered_table, split_bootstrap};
use letopis_core::admin::{
    BootstrapKind, KeyLayer, KeyView, SectionSource, SectionView, ValueKind, ValueType,
};
use toml::Table;

use crate::error::HubError;
use crate::settings::overlay_table;
use crate::settings_ops::{SettingsCtx, file_table, stored};
use crate::settings_path::parse_path;

/// Whether `key` (a bootstrap entry) lies inside `section`, and whether it is the whole section.
fn bootstrap_kind(section: &str) -> Option<bool> {
    BOOTSTRAP_KEYS
        .iter()
        .find_map(|key| match key.split_once('.') {
            None => (*key == section).then_some(true),
            Some((head, _)) => (head == section).then_some(false),
        })
}

/// `letopis settings list`: one line per section with where it comes from.
///
/// # Errors
///
/// [`HubError::Config`] when the file is not TOML; [`HubError::Database`] on store failure.
pub async fn list(ctx: &SettingsCtx<'_>) -> Result<String, HubError> {
    let file = file_table(ctx)?;
    let db = stored(ctx).await?;
    let names: BTreeSet<&String> = file.keys().chain(db.keys()).collect();
    let mut out = String::new();
    for name in names {
        let source = match (file.contains_key(name), db.contains_key(name)) {
            (true, true) => "db+file",
            (false, true) => "db",
            _ => "file",
        };
        let mark = match bootstrap_kind(name) {
            Some(true) => " (bootstrap)",
            Some(false) => " (partly bootstrap)",
            None => "",
        };
        out.push_str(&format!("{name:<16}{source}{mark}\n"));
    }
    Ok(out)
}

/// The effective settings (file, then stored sections, then env), as a table.
async fn effective(ctx: &SettingsCtx<'_>) -> Result<Table, HubError> {
    let overlay = overlay_table(&stored(ctx).await?)?;
    Ok(layered_table(ctx.file_text, &overlay, ctx.env)?)
}

/// Hides every literal in a secret field; references stay. `pub(crate)` for the
/// change diff, which masks a stored section before diffing it.
pub(crate) fn mask_secrets(table: &mut Table) {
    for field in SECRET_FIELDS {
        let segments: Vec<&str> = field.split('.').collect();
        mask_at(table, &segments);
    }
}

fn mask_at(table: &mut Table, segments: &[&str]) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    for (key, value) in table.iter_mut() {
        if *first != "*" && key != first {
            continue;
        }
        if rest.is_empty() {
            let reference = value.as_str().is_some_and(is_reference);
            if !reference {
                *value = toml::Value::String("<literal hidden>".to_string());
            }
        } else if let Some(inner) = value.as_table_mut() {
            mask_at(inner, rest);
        }
    }
}

/// `letopis settings get [path]`: the effective value as TOML; secret fields show their
/// reference, never a value. No path prints every non-bootstrap section.
///
/// # Errors
///
/// [`HubError::Settings`] for a bad path, a bootstrap path or a path nothing holds.
pub async fn get(ctx: &SettingsCtx<'_>, path: Option<&str>) -> Result<String, HubError> {
    let mut table = effective(ctx).await?;
    mask_secrets(&mut table);
    let Some(path) = path else {
        let (_, rest) = split_bootstrap(&table);
        return render(&rest);
    };
    let (section, keys) = parse_path(path)?;
    if BOOTSTRAP_KEYS.iter().any(|b| *b == section || *b == path) {
        return Err(HubError::Settings(format!(
            "{path} is a bootstrap key: it lives in the config file only"
        )));
    }
    let mut node = table.get(&section);
    for key in &keys {
        node = node.and_then(|n| n.as_table()).and_then(|t| t.get(key));
    }
    let Some(value) = node else {
        return Err(HubError::Settings(format!("{path} is not set")));
    };
    // Wrap the value in its path, so a scalar prints as `[section]\nkey = value`.
    let mut wrapped = value.clone();
    for name in keys.iter().rev() {
        wrapped = toml::Value::Table(Table::from_iter([(name.clone(), wrapped)]));
    }
    render(&Table::from_iter([(section, wrapped)]))
}

fn render(table: &Table) -> Result<String, HubError> {
    toml::to_string(table).map_err(|e| HubError::Settings(format!("cannot print: {e}")))
}

/// Whether a dotted `path` lies in a [`SECRET_FIELDS`] entry (`*` stands for exactly one
/// segment, the same rule as [`mask_at`]).
fn is_secret_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    SECRET_FIELDS.iter().any(|field| {
        let pattern: Vec<&str> = field.split('.').collect();
        pattern.len() == segments.len()
            && pattern
                .iter()
                .zip(&segments)
                .all(|(part, segment)| *part == "*" || *part == *segment)
    })
}

/// Every leaf of `table` under `prefix`: any non-table value, including arrays, at the
/// dotted path; tables nest deeper.
fn leaves(table: &Table, prefix: &str, out: &mut Vec<(String, toml::Value)>) {
    for (key, value) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            toml::Value::Table(inner) => leaves(inner, &path, out),
            other => out.push((path, other.clone())),
        }
    }
}

fn lookup(leaves: &[(String, toml::Value)], path: &str) -> Option<toml::Value> {
    leaves
        .iter()
        .find(|(leaf, _)| leaf == path)
        .map(|(_, value)| value.clone())
}

/// One leaf as the user sees it: masked before the value is read, so a literal in a secret
/// field never reaches a [`KeyView`].
fn key_view(
    path: &str,
    value: &toml::Value,
    raw: &[(String, toml::Value)],
    no_env: &[(String, toml::Value)],
    overlay: &[(String, toml::Value)],
) -> KeyView {
    let kind = if is_secret_path(path) {
        // The raw, unmasked value decides: a reference stays visible, everything else is
        // hidden (a non-string in a secret field is not a reference either).
        match lookup(raw, path) {
            Some(value) if value.as_str().is_some_and(is_reference) => ValueKind::Reference,
            _ => ValueKind::Hidden,
        }
    } else if value.as_str().is_some_and(is_reference) {
        ValueKind::Reference
    } else {
        ValueKind::Plain
    };
    let layer = if !no_env
        .iter()
        .any(|(leaf, no_env_value)| leaf == path && no_env_value == value)
    {
        KeyLayer::Env
    } else if overlay.iter().any(|(leaf, _)| leaf == path) {
        KeyLayer::Db
    } else {
        KeyLayer::File
    };
    let (ty, items) = value_type(value);
    KeyView {
        path: path.to_string(),
        value: display(value, kind),
        kind,
        layer,
        ty,
        items,
    }
}

/// The value's type and, for a [`ValueType::List`], its scalar items as text:
/// a boolean is [`ValueType::Bool`], an integer or float [`ValueType::Number`], a string
/// [`ValueType::Text`], an array of only scalars [`ValueType::List`]; an array holding a
/// table, a nested array or a datetime, a datetime leaf and a table are
/// [`ValueType::Complex`] with no items.
fn value_type(value: &toml::Value) -> (ValueType, Vec<String>) {
    match value {
        toml::Value::Boolean(_) => (ValueType::Bool, Vec::new()),
        toml::Value::Integer(_) | toml::Value::Float(_) => (ValueType::Number, Vec::new()),
        toml::Value::String(_) => (ValueType::Text, Vec::new()),
        toml::Value::Datetime(_) | toml::Value::Table(_) => (ValueType::Complex, Vec::new()),
        toml::Value::Array(items) => match scalar_items(items) {
            Some(items) => (ValueType::List, items),
            None => (ValueType::Complex, Vec::new()),
        },
    }
}

/// Every item of an array as display text when all of them are scalars (string, integer,
/// float, boolean); `None` when one is a table, a nested array or a datetime.
fn scalar_items(items: &[toml::Value]) -> Option<Vec<String>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_) => out.push(display(item, ValueKind::Plain)),
            _ => return None,
        }
    }
    Some(out)
}

/// The text a key shows: strings without quotes, other values as TOML writes them; a hidden
/// literal shows the fixed text.
fn display(value: &toml::Value, kind: ValueKind) -> String {
    match kind {
        ValueKind::Hidden => "<literal hidden>".to_string(),
        ValueKind::Plain | ValueKind::Reference => match value.as_str() {
            Some(text) => text.to_string(),
            None => value.to_string(),
        },
    }
}

/// `letopis settings list` as data: every section from the file and the database,
/// sorted, with its keys as the user sees them. A whole bootstrap section has no keys; a
/// partly bootstrap one omits its bootstrap keys.
///
/// # Errors
///
/// [`HubError::Config`] when the file is not TOML; [`HubError::Settings`] when a stored
/// section is not an object; [`HubError::Database`] on store failure.
pub async fn sections(ctx: &SettingsCtx<'_>) -> Result<Vec<SectionView>, HubError> {
    let file = file_table(ctx)?;
    let db = stored(ctx).await?;
    let overlay = overlay_table(&db)?;
    let names: BTreeSet<&String> = file.keys().chain(db.keys()).collect();
    // The effective tables, masked before any value is read, with and without the
    // environment (the layer rule), and the unmasked one with the environment (the
    // reference rule); the stored overlay flattened the same way.
    let mut with_env = layered_table(ctx.file_text, &overlay, ctx.env)?;
    mask_secrets(&mut with_env);
    let (_, with_env) = split_bootstrap(&with_env);
    let mut no_env = layered_table(ctx.file_text, &overlay, &BTreeMap::new())?;
    mask_secrets(&mut no_env);
    let (_, no_env) = split_bootstrap(&no_env);
    let raw = layered_table(ctx.file_text, &overlay, ctx.env)?;
    let (_, raw) = split_bootstrap(&raw);
    let mut raw_leaves = Vec::new();
    leaves(&raw, "", &mut raw_leaves);
    let mut no_env_leaves = Vec::new();
    leaves(&no_env, "", &mut no_env_leaves);
    let mut overlay_leaves = Vec::new();
    leaves(&overlay, "", &mut overlay_leaves);
    let mut out = Vec::new();
    for name in names {
        let source = match (file.contains_key(name), db.contains_key(name)) {
            (true, true) => SectionSource::DbAndFile,
            (false, true) => SectionSource::Db,
            _ => SectionSource::File,
        };
        let bootstrap = match bootstrap_kind(name) {
            Some(true) => BootstrapKind::Whole,
            Some(false) => BootstrapKind::Partly,
            None => BootstrapKind::No,
        };
        let mut keys = Vec::new();
        if bootstrap != BootstrapKind::Whole
            && let Some(table) = with_env.get(name).and_then(toml::Value::as_table)
        {
            let mut section_leaves = Vec::new();
            leaves(table, name, &mut section_leaves);
            section_leaves.sort_by(|a, b| a.0.cmp(&b.0));
            for (path, value) in section_leaves {
                keys.push(key_view(
                    &path,
                    &value,
                    &raw_leaves,
                    &no_env_leaves,
                    &overlay_leaves,
                ));
            }
        }
        out.push(SectionView {
            name: (*name).clone(),
            source,
            bootstrap,
            keys,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_path_matches_the_field_rule() {
        assert!(is_secret_path("database.url"));
        assert!(is_secret_path("providers.main.api_key"));
        assert!(!is_secret_path("providers.main.model"));
        assert!(!is_secret_path("providers.api_key"));
        assert!(!is_secret_path("general.time_zone"));
        assert!(!is_secret_path("discord.tokens"));
    }

    #[test]
    fn leaves_flatten_tables_into_dotted_paths() {
        let table: Table = r#"
            listen = "127.0.0.1:8790"
            recall_floor = 0.6

            [sub]
            key = "v"
        "#
        .parse()
        .unwrap();
        let mut out = Vec::new();
        leaves(&table, "api", &mut out);
        let paths: Vec<&str> = out.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, ["api.listen", "api.recall_floor", "api.sub.key"]);
    }
}
