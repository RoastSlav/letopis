//! The key mechanics of the settings state: the raw text read
//! as TOML, keys written and removed, the collector's inline table spread into
//! the client's keys, the diff texts and the id hex rules. [`super::Settings`]
//! calls them; the settings' own state lives in [`super`].

use std::collections::BTreeMap;

use letopis_core::admin::{DiffLine, KeyLayer, KeyView, SectionView, ValueKind, ValueType};

use super::UndoStep;

/// The sections' leaves as one map, path to shown text: the pending count's
/// currency, the collector's keys excluded — the real
/// `pending_count` leaves them out, the collector waits for no restart.
pub(super) fn leaves(sections: &[SectionView]) -> BTreeMap<String, String> {
    sections
        .iter()
        .filter(|section| section.name != "collector")
        .flat_map(|section| section.keys.iter())
        .map(|key| (key.path.clone(), key_text(key)))
        .collect()
}

/// The first path segment: the section the key stands in.
pub(super) fn section_of(path: &str) -> String {
    path.split('.').next().unwrap_or(path).to_string()
}

/// Whether the path is the collector page's write: `collector.<client>`, two
/// segments, no more.
pub(super) fn collector_table_path(path: &str) -> bool {
    let mut parts = path.split('.');
    parts.next() == Some("collector") && parts.next().is_some() && parts.next().is_none()
}

/// The client a `collector.<client>` path names.
pub(super) fn client_of(path: &str) -> &str {
    path.split('.').nth(1).unwrap_or_default()
}

/// The raw text as a TOML value: TOML when it is TOML, a string otherwise —
/// the way the command line reads it. The bare value parses, not a
/// document: `30` is a number, `hello` is text.
pub(super) fn parse_raw(raw: &str) -> toml::Value {
    raw.parse::<toml::Value>()
        .unwrap_or_else(|_| toml::Value::String(raw.to_string()))
}

/// One write of a single key: the old key into the undo steps, the diff line,
/// the new key in its place. A hidden field keeps its kind, and its diff lines
/// hold the mask, never the literal: a literal-to-
/// literal change shows no line, the way the real diff masks both sides.
pub(super) fn write_key(
    section: &mut SectionView,
    path: &str,
    value: toml::Value,
    steps: &mut Vec<UndoStep>,
    lines: &mut Vec<DiffLine>,
) -> Result<(), String> {
    let position = section
        .keys
        .iter()
        .position(|existing| existing.path == path);
    let mut key = key_from_raw(path, &value);
    if let Some(at) = position {
        key.kind = section.keys[at].kind;
    }
    match position {
        Some(at) => {
            let previous = section.keys[at].clone();
            let from = key_text(&previous);
            let to = key_text(&key);
            if from != to {
                lines.push(DiffLine::Changed {
                    path: path.into(),
                    from,
                    to,
                });
            }
            section.keys[at] = key;
            steps.push(UndoStep::Key {
                path: path.into(),
                old: Some(previous),
            });
        }
        None => {
            lines.push(DiffLine::Added {
                path: path.into(),
                value: key_text(&key),
            });
            section.keys.push(key);
            steps.push(UndoStep::Key {
                path: path.into(),
                old: None,
            });
        }
    }
    Ok(())
}

/// The collector's inline table spread into the client's keys: every key under
/// `collector.<client>.` is replaced by the table's fields, the old keys into
/// the undo steps and the diff lines.
pub(super) fn expand_collector(
    section: &mut SectionView,
    client: &str,
    raw: &str,
    steps: &mut Vec<UndoStep>,
    lines: &mut Vec<DiffLine>,
) -> Result<(), String> {
    let Ok(toml::Value::Table(table)) = raw.parse::<toml::Value>() else {
        return Err("settings: the collector settings must be a TOML table".into());
    };
    let prefix = format!("collector.{client}.");
    let old: BTreeMap<String, KeyView> = section
        .keys
        .iter()
        .filter(|key| key.path.starts_with(&prefix))
        .map(|key| (key.path.clone(), key.clone()))
        .collect();
    let mut fresh: Vec<KeyView> = Vec::new();
    for (member, sub) in &table {
        let toml::Value::Table(fields) = sub else {
            return Err(format!(
                "settings: the collector field {member} must be a table"
            ));
        };
        for (field, value) in fields {
            let path = format!("{prefix}{member}.{field}");
            let key = key_from_raw(&path, value);
            match old.get(&path) {
                // A Changed line stands only when the value differs: the real diff shows no line for equal
                // leaves.
                Some(previous) => {
                    let from = key_text(previous);
                    let to = key_text(&key);
                    if from != to {
                        lines.push(DiffLine::Changed {
                            path: path.clone(),
                            from,
                            to,
                        });
                    }
                }
                None => lines.push(DiffLine::Added {
                    path: path.clone(),
                    value: key_text(&key),
                }),
            }
            fresh.push(key);
        }
    }
    let mut touched: Vec<String> = old.keys().cloned().collect();
    for key in &fresh {
        if !touched.contains(&key.path) {
            touched.push(key.path.clone());
        }
    }
    for path in touched {
        steps.push(UndoStep::Key {
            path: path.clone(),
            old: old.get(&path).cloned(),
        });
    }
    for path in old.keys() {
        if !fresh.iter().any(|key| key.path == *path) {
            lines.push(DiffLine::Removed {
                path: path.clone(),
                value: key_text(&old[path]),
            });
        }
    }
    section.keys.retain(|key| !key.path.starts_with(&prefix));
    section.keys.extend(fresh);
    Ok(())
}

/// Remove every key under `collector.<client>.`; whether any stood.
pub(super) fn remove_prefix(
    section: &mut SectionView,
    client: &str,
    steps: &mut Vec<UndoStep>,
    lines: &mut Vec<DiffLine>,
) -> bool {
    let prefix = format!("collector.{client}.");
    let old: Vec<KeyView> = section
        .keys
        .iter()
        .filter(|key| key.path.starts_with(&prefix))
        .cloned()
        .collect();
    if old.is_empty() {
        return false;
    }
    for previous in &old {
        lines.push(DiffLine::Removed {
            path: previous.path.clone(),
            value: key_text(previous),
        });
        steps.push(UndoStep::Key {
            path: previous.path.clone(),
            old: Some(previous.clone()),
        });
    }
    section.keys.retain(|key| !key.path.starts_with(&prefix));
    true
}

/// Remove one key; whether it stood.
pub(super) fn remove_key(
    section: &mut SectionView,
    path: &str,
    steps: &mut Vec<UndoStep>,
    lines: &mut Vec<DiffLine>,
) -> bool {
    let Some(at) = section.keys.iter().position(|key| key.path == path) else {
        return false;
    };
    let previous = section.keys.remove(at);
    lines.push(DiffLine::Removed {
        path: path.into(),
        value: key_text(&previous),
    });
    steps.push(UndoStep::Key {
        path: path.into(),
        old: Some(previous),
    });
    true
}

/// One key as the page shows it: the type, the display text and the list's
/// scalar items, all read off the TOML value.
fn key_from_raw(path: &str, value: &toml::Value) -> KeyView {
    let (ty, text, items) = match value {
        toml::Value::String(text) => (ValueType::Text, text.clone(), Vec::new()),
        toml::Value::Boolean(flag) => (ValueType::Bool, flag.to_string(), Vec::new()),
        toml::Value::Integer(number) => (ValueType::Number, number.to_string(), Vec::new()),
        toml::Value::Float(number) => (ValueType::Number, number.to_string(), Vec::new()),
        toml::Value::Array(list) => {
            let items: Vec<String> = list.iter().map(item_text).collect();
            let ty = if list.iter().all(is_scalar) {
                ValueType::List
            } else {
                ValueType::Complex
            };
            (ty, value.to_string(), items)
        }
        other => (ValueType::Complex, other.to_string(), Vec::new()),
    };
    KeyView {
        path: path.into(),
        value: text,
        kind: ValueKind::Plain,
        layer: KeyLayer::Db,
        ty,
        items,
    }
}

/// Whether a TOML value is a scalar the list's items can be.
fn is_scalar(value: &toml::Value) -> bool {
    matches!(
        value,
        toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
    )
}

/// One list item as text: strings without quotes, the rest as TOML writes them.
fn item_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// One key's value as the page and the diff show it — strings with quotes —
/// and a hidden field's literal as the mask, never the value: the real diff masks secret fields on both sides, so a literal in
/// one stands as `<literal hidden>` here too.
pub(super) fn key_text(key: &KeyView) -> String {
    if key.kind == ValueKind::Hidden {
        return "<literal hidden>".to_string();
    }
    match key.ty {
        ValueType::Text => toml::Value::String(key.value.clone()).to_string(),
        ValueType::List => format!("[{}]", key.items.join(", ")),
        _ => key.value.clone(),
    }
}

/// The real `guard_trust`'s refusal on the web surface (b, a): a change whose after state holds a
/// `providers.<name>.trusted` leaf explicitly true that was not true before
/// refuses — a provider becomes trusted only through the trust command, which
/// asks for confirmation. The before side reads the written keys and, where a
/// provider holds none, the flag the running hub started with (`start`), the way
/// the real guard reads the config file under the stored overlay; a provider the
/// start list does not name counts on the explicit write alone. The words are
/// the real guard's web wording, with the hub's `settings:` prefix.
pub(super) fn guard_trust(
    before: &[KeyView],
    after: &[KeyView],
    start: &[(String, bool)],
) -> Option<String> {
    for key in after {
        let Some(rest) = key.path.strip_prefix("providers.") else {
            continue;
        };
        let Some(name) = rest.strip_suffix(".trusted") else {
            continue;
        };
        if key.value != "true" {
            continue;
        }
        let written = before
            .iter()
            .find(|old| old.path == key.path)
            .map(|old| old.value == "true");
        let started = start
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, flag)| *flag);
        if written.or(started) != Some(true) {
            return Some(format!(
                "settings: that would make {name} trusted with sensitive data: trust it on the AI connections page"
            ));
        }
    }
    None
}

/// The input as simple lowercase hex, dashes gone; for the id matching.
pub(super) fn hex_only(change: &str) -> String {
    change
        .chars()
        .filter(|char| *char != '-')
        .flat_map(|char| char.to_lowercase())
        .collect()
}

/// A UUID's text as simple hex, dashes gone.
pub(super) fn simple_hex(full: &str) -> String {
    full.chars().filter(|char| *char != '-').collect()
}

/// The last 8 characters of a change id's text: its short id.
pub(super) fn short_of(full: &str) -> String {
    let tail: String = full.chars().rev().take(8).collect();
    tail.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The raw text reads like the command line reads it: TOML when it is
    /// TOML, a string otherwise.
    #[test]
    fn the_raw_text_reads_like_the_command_line() {
        assert_eq!(parse_raw("hello"), toml::Value::String("hello".into()));
        assert_eq!(parse_raw("30"), toml::Value::Integer(30));
        assert_eq!(parse_raw("true"), toml::Value::Boolean(true));
        assert_eq!(parse_raw("\"x\""), toml::Value::String("x".into()));
    }
}
