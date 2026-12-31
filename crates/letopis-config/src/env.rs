//! `LETOPIS_<SECTION>_<KEY>` environment overrides, applied to the parsed TOML table before
//! deserialization. The value is parsed as the TOML type of the existing value (integer —
//! or a finite float, which load then refuses for an integer field — bool, string, float).
//! Unknown sections and keys are ignored, and a value that is refused is never printed.
//! The nested sections (`reasoning`, `providers`, `roles`), `plugins` and `collector` are
//! never overridden this way.

use std::collections::BTreeMap;

use toml::{Table, Value};

/// The sections that may be overridden (lowercased, matched case-insensitively as a prefix
/// of the rest of the variable name, which must then start with `_`). `reasoning`,
/// `providers` and `roles` are deliberately absent: their values are nested tables.
/// `plugins` (a bootstrap key) and `collector` are absent too.
const SECTIONS: [&str; 19] = [
    "general",
    "database",
    "secrets",
    "discord",
    "channels",
    "telegram",
    "ntfy",
    "api",
    "web",
    "vault",
    "speech",
    "embeddings",
    "schedule",
    "dreaming",
    "pricing",
    "budget",
    "answer",
    "search",
    "attention",
];

/// Applies every matching `LETOPIS_*` override in `env` to `table`, in place.
pub(crate) fn apply_overrides(table: &mut Table, env: &BTreeMap<String, String>) {
    for (name, value) in env {
        let Some(rest) = name.strip_prefix("LETOPIS_") else {
            continue;
        };
        let Some(section_name) = SECTIONS
            .iter()
            .find(|section| rest.starts_with(section.to_uppercase().as_str()))
        else {
            continue;
        };
        // The remainder must start with `_`; the rest, lowercased, is the key.
        let Some(key) = rest[section_name.len()..]
            .strip_prefix('_')
            .map(str::to_lowercase)
        else {
            continue;
        };
        let Some(section) = table.get_mut(*section_name) else {
            continue;
        };
        let Some(inner) = section.as_table_mut() else {
            continue;
        };
        let Some(existing) = inner.get(&key) else {
            continue;
        };
        let replacement = match existing {
            Value::Integer(_) => integer_override(value),
            Value::Float(_) => finite_float(value).map(Value::from),
            Value::Boolean(_) => value.parse::<bool>().ok().map(Value::from),
            Value::String(_) => Some(Value::String(value.clone())),
            _ => None,
        };
        if let Some(replacement) = replacement {
            inner.insert(key, replacement);
        }
    }
}

/// The override for a key that holds an integer: an `i64` when the value is one, else a
/// finite float — so `monthly_usd = 50` takes `12.5`, and an integer field then refuses
/// the float at load with the normal type error (never the value).
fn integer_override(value: &str) -> Option<Value> {
    if let Ok(number) = value.parse::<i64>() {
        return Some(Value::from(number));
    }
    finite_float(value).map(Value::from)
}

/// A finite `f64` override: `nan`, `inf` and garbage are ignored.
fn finite_float(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}
