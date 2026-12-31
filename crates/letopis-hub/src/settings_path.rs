//! Settings paths and values as the command line writes them: `section.key.sub`, and
//! a value read as TOML when it is one, as a plain string otherwise.

use serde_json::{Map, Number, Value};

use crate::error::HubError;

/// Splits `section.key[.sub…]` into the section and the keys below it. The keys may be empty
/// (the path names a whole section). Empty segments are refused.
///
/// # Errors
///
/// [`HubError::Settings`] when the path is empty or has an empty segment.
pub fn parse_path(path: &str) -> Result<(String, Vec<String>), HubError> {
    let mut parts: Vec<&str> = path.split('.').collect();
    if parts.iter().any(|part| part.trim().is_empty()) {
        return Err(HubError::Settings(format!(
            "'{path}' is not a settings path: use section.key or section.key.sub"
        )));
    }
    let section = parts.remove(0).trim().to_string();
    Ok((
        section,
        parts.iter().map(|p| p.trim().to_string()).collect(),
    ))
}

/// Reads a command-line value. A TOML integer, finite float, bool, string, array or table is
/// taken as that; anything else (`07:00`, `nan`, a datetime, text that is not TOML) is the
/// string as typed. Quote it (`'"true"'`) to force a string.
pub fn parse_value(raw: &str) -> Value {
    let as_string = || Value::String(raw.to_string());
    let Ok(table) = toml::from_str::<toml::Table>(&format!("v = {raw}")) else {
        return as_string();
    };
    if table.len() != 1 {
        return as_string();
    }
    table
        .get("v")
        .and_then(toml_to_json)
        .unwrap_or_else(as_string)
}

/// A TOML value as JSON; `None` for a datetime or a non-finite float anywhere inside.
pub fn toml_to_json(value: &toml::Value) -> Option<Value> {
    Some(match value {
        toml::Value::String(text) => Value::String(text.clone()),
        toml::Value::Integer(int) => Value::Number((*int).into()),
        toml::Value::Float(float) => Value::Number(Number::from_f64(*float)?),
        toml::Value::Boolean(flag) => Value::Bool(*flag),
        toml::Value::Datetime(_) => return None,
        toml::Value::Array(items) => {
            Value::Array(items.iter().map(toml_to_json).collect::<Option<_>>()?)
        }
        toml::Value::Table(table) => {
            let mut map = Map::new();
            for (key, item) in table {
                map.insert(key.clone(), toml_to_json(item)?);
            }
            Value::Object(map)
        }
    })
}

/// Sets `keys` inside `section` (creating nested objects) to `value`.
///
/// # Errors
///
/// [`HubError::Settings`] when a key on the way holds a value that is not an object.
pub fn set_in(
    section: &mut Map<String, Value>,
    keys: &[String],
    value: Value,
) -> Result<(), HubError> {
    let Some((last, parents)) = keys.split_last() else {
        return Ok(());
    };
    let mut at = section;
    for key in parents {
        let entry = at
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(inner) = entry else {
            return Err(HubError::Settings(format!(
                "{key} holds a value, not a table; unset it first"
            )));
        };
        at = inner;
    }
    at.insert(last.clone(), value);
    Ok(())
}

/// Removes `keys` from `section` and prunes the tables that become empty on the way up.
/// False when the key was not there.
pub fn remove_in(section: &mut Map<String, Value>, keys: &[String]) -> bool {
    let Some((first, rest)) = keys.split_first() else {
        return false;
    };
    if rest.is_empty() {
        return section.remove(first).is_some();
    }
    let Some(Value::Object(inner)) = section.get_mut(first) else {
        return false;
    };
    let removed = remove_in(inner, rest);
    if removed && inner.is_empty() {
        section.remove(first);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_split_into_section_and_keys() {
        assert_eq!(
            parse_path("schedule.morning").unwrap(),
            ("schedule".to_string(), vec!["morning".to_string()])
        );
        let (section, keys) = parse_path("providers.codex.model").unwrap();
        assert_eq!(section, "providers");
        assert_eq!(keys, ["codex", "model"]);
        assert_eq!(parse_path("schedule").unwrap().1.len(), 0);
    }

    #[test]
    fn bad_paths_are_refused() {
        for bad in ["", ".x", "x.", "a..b", " "] {
            assert!(parse_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn values_are_read_as_toml_or_taken_as_text() {
        assert_eq!(parse_value("07:00"), json!("07:00"));
        assert_eq!(parse_value("true"), json!(true));
        assert_eq!(parse_value("3"), json!(3));
        assert_eq!(parse_value("1.5"), json!(1.5));
        assert_eq!(parse_value(r#"["a"]"#), json!(["a"]));
        assert_eq!(parse_value("{ a = 1 }"), json!({"a": 1}));
        assert_eq!(parse_value("nan"), json!("nan"));
        assert_eq!(parse_value("inf"), json!("inf"));
        assert_eq!(parse_value("2026-12-19"), json!("2026-12-19"));
        assert_eq!(parse_value("sk-x"), json!("sk-x"));
        assert_eq!(parse_value(r#""true""#), json!("true"));
        assert_eq!(parse_value("1\nother = 2"), json!("1\nother = 2"));
    }

    #[test]
    fn set_creates_nested_tables_and_remove_prunes_them() {
        let mut section = Map::new();
        let keys = |s: &str| s.split('.').map(str::to_string).collect::<Vec<_>>();
        set_in(&mut section, &keys("codex.model"), json!("m")).unwrap();
        assert_eq!(
            Value::Object(section.clone()),
            json!({"codex": {"model": "m"}})
        );
        assert!(set_in(&mut section, &keys("codex.model.x"), json!(1)).is_err());
        assert!(!remove_in(&mut section, &keys("codex.nope")));
        assert!(remove_in(&mut section, &keys("codex.model")));
        assert!(section.is_empty());
    }
}
