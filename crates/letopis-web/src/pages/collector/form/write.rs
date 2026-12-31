//! Writing what is stored: [`inline_table`] renders one client's
//! object as the inline TOML table the settings path takes, and [`client_views`]
//! reads the stored `collector` keys back as the page's cards, with
//! [`fingerprint`] — the SHA-256 of the stored object's canonical JSON a form
//! carries so a save notices a section that changed since.

use std::collections::BTreeMap;

use letopis_core::admin::{KeyLayer, KeyView, ValueType};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::parse::client_name_ok;
use super::{FIELDS, Field, FieldSpec, Kind, Mode, StoredClient};

/// The JSON map as inline TOML table text: `{ firefox = { enabled = true } }`,
/// strings through TOML's own quoting, arrays `[..]`, numbers and bools bare. An
/// empty map is `{}`.
#[must_use]
pub fn inline_table(map: &Map<String, Value>) -> String {
    if map.is_empty() {
        return "{}".to_string();
    }
    let inner: Vec<String> = map
        .iter()
        .map(|(key, value)| format!("{key} = {}", inline_value(value)))
        .collect();
    format!("{{ {}}}", inner.join(", "))
}

/// One value as inline TOML text.
fn inline_value(value: &Value) -> String {
    match value {
        Value::String(text) => toml::Value::String(text.clone()).to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(inline_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        // A member's object: the nested inline table, as the section holds it.
        Value::Object(inner) => inline_table(inner),
        // No other kind reaches here: every field is a bool, a list or a number.
        other => toml::Value::String(other.to_string()).to_string(),
    }
}

/// The stored `collector` keys as one card per client: a stored key puts its
/// field in [`Mode::Set`] with its value, a key of the wrong type (or one the hub
/// serves only from the file) shows as [`Mode::Local`] with [`Field::ignored`], and
/// every field of [`FIELDS`] the section does not hold shows as [`Mode::Local`]
/// with nothing in it.
#[must_use]
pub fn client_views(keys: &[KeyView]) -> Vec<StoredClient> {
    parts_of(keys)
        .into_iter()
        .map(|(name, mut parts)| {
            let mut fields = BTreeMap::new();
            for spec in FIELDS {
                fields.insert(
                    spec.name(),
                    parts.fields.remove(&spec.name()).unwrap_or_default(),
                );
            }
            StoredClient {
                name,
                fields,
                fingerprint: fingerprint(&parts.object),
            }
        })
        .collect()
}

/// One client's stored object: the keys of `collector.<name>` as the JSON object
/// they build, empty when the section holds no key for that client. The save
/// fingerprints it to notice a section that changed since the page opened.
#[must_use]
pub fn stored_object(keys: &[KeyView], client: &str) -> Map<String, Value> {
    parts_of(keys)
        .get(client)
        .map_or_else(Map::new, |parts| parts.object.clone())
}

/// The stored keys gathered per client: its fields and the object they build.
fn parts_of(keys: &[KeyView]) -> BTreeMap<String, Parts> {
    let mut parts: BTreeMap<String, Parts> = BTreeMap::new();
    for key in keys {
        let Some((name, spec, field, value)) = stored_field(key) else {
            continue;
        };
        let entry = parts.entry(name).or_default();
        entry.fields.insert(spec.name(), field);
        let member = entry
            .object
            .entry(spec.member.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(fields) = member.as_object_mut() {
            fields.insert(spec.key.to_string(), value);
        }
    }
    parts
}

/// One client's stored part: its fields and the object the fingerprint reads.
#[derive(Default)]
struct Parts {
    fields: BTreeMap<String, Field>,
    object: Map<String, Value>,
}

/// The SHA-256 (hex) of `object`'s canonical JSON: the fingerprint a card's form
/// carries and the save compares with the stored one.
#[must_use]
pub fn fingerprint(object: &Map<String, Value>) -> String {
    // A JSON object always prints; an error here would mean a value that is not
    // JSON at all, and an empty fingerprint only refuses the next save.
    let json = serde_json::to_string(object).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(json.as_bytes());
    hex::encode(hasher.finalize())
}

/// The fingerprint of an empty object: what a client with no stored section
/// carries, so a save still notices a section that appeared since.
#[must_use]
pub fn empty_fingerprint() -> String {
    fingerprint(&Map::new())
}

/// One stored key as `(client, field, value)`: the path must be
/// `collector.<client>.<member>.<key>` with a known member and key and a client
/// name of the shape the page writes. A known key never comes back as `None`: a
/// key the layer `Db` does not decide, or one whose value is of the wrong type,
/// comes back with [`Field::ignored`] — the card shows it in `local` with the
/// warning line, and a save without it removes it. `None` is for a path that is
/// not one of the page's fields at all.
fn stored_field(key: &KeyView) -> Option<(String, &'static FieldSpec, Field, Value)> {
    let mut parts = key.path.split('.');
    let (_section, client, member, field, extra) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    );
    if extra.is_some() || !client_name_ok(client.unwrap_or("")) {
        return None;
    }
    let spec = FIELDS
        .iter()
        .find(|spec| spec.member == member.unwrap_or("") && spec.key == field.unwrap_or(""))?;
    let stored = key.layer == KeyLayer::Db;
    let value = match spec.kind {
        Kind::Bool if stored && key.ty == ValueType::Bool => Field {
            mode: Mode::Set,
            yes: Some(key.value == "true"),
            text: String::new(),
            ignored: false,
        },
        Kind::List if stored && key.ty == ValueType::List => Field {
            mode: Mode::Set,
            yes: None,
            text: key.items.join("\n"),
            ignored: false,
        },
        Kind::Number if stored && key.ty == ValueType::Number => Field {
            // Any stored integer is shown as it is, even over the page's limit:
            // the save that posts it is refused visibly, and nothing is dropped
            // silently.
            mode: Mode::Set,
            yes: None,
            text: key.value.clone(),
            ignored: false,
        },
        // The stored value is of the wrong type, or the hub does not serve it:
        // the field shows in `local` with the warning line.
        _ => {
            return Some((
                client.unwrap_or("").to_string(),
                spec,
                Field {
                    mode: Mode::Local,
                    yes: None,
                    text: String::new(),
                    ignored: true,
                },
                Value::String(key.value.clone()),
            ));
        }
    };
    Some((client.unwrap_or("").to_string(), spec, value, json_of(key)))
}

/// One stored key as the JSON value its fingerprint counts.
fn json_of(key: &KeyView) -> Value {
    match key.ty {
        ValueType::Bool => Value::Bool(key.value == "true"),
        ValueType::Number => key
            .value
            .trim()
            .parse::<i64>()
            .map_or_else(|_| Value::String(key.value.clone()), |count| count.into()),
        ValueType::List => Value::Array(
            key.items
                .iter()
                .map(|item| Value::String(item.clone()))
                .collect::<Vec<_>>(),
        ),
        _ => Value::String(key.value.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One stored key as the hub's section list answers it.
    fn key(path: &str, ty: ValueType, value: &str, items: &[&str], layer: KeyLayer) -> KeyView {
        KeyView {
            path: path.to_string(),
            value: value.to_string(),
            kind: letopis_core::admin::ValueKind::Plain,
            layer,
            ty,
            items: items.iter().map(|item| item.to_string()).collect(),
        }
    }

    #[test]
    fn a_stored_value_of_the_wrong_type_shows_as_local_with_a_warning() {
        let keys = vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Text,
                "yes",
                &[],
                KeyLayer::Db,
            ),
            key(
                "collector.laptop.folders.paths",
                ValueType::List,
                "[\"~/notes\"]",
                &["~/notes"],
                KeyLayer::File,
            ),
            key(
                "collector.laptop.folders.max_files",
                ValueType::Number,
                "50000",
                &[],
                KeyLayer::Db,
            ),
            // Over the page's limit, still shown as it is:
            // the save that posts it is refused, and nothing is dropped silently.
            key(
                "collector.table.folders.max_files",
                ValueType::Number,
                "99999999",
                &[],
                KeyLayer::Db,
            ),
        ];
        let views = client_views(&keys);
        assert_eq!(views.len(), 2);
        let client = &views[0];
        assert_eq!(client.name, "laptop");
        let enabled = &client.fields["firefox_enabled"];
        assert_eq!(enabled.mode, Mode::Local);
        assert!(enabled.ignored);
        let paths = &client.fields["folders_paths"];
        assert_eq!(paths.mode, Mode::Local);
        assert!(paths.ignored);
        let max_files = &client.fields["folders_max_files"];
        assert_eq!(max_files.mode, Mode::Set);
        assert_eq!(max_files.text, "50000");
        assert!(!max_files.ignored);
        let table = &views[1];
        assert_eq!(table.name, "table");
        let big = &table.fields["folders_max_files"];
        assert_eq!(big.mode, Mode::Set);
        assert_eq!(big.text, "99999999");
        assert!(!big.ignored);
    }

    #[test]
    fn inline_table_escapes_quotes_and_backslashes() {
        // A host that carries a quote, a backslash and something that would end
        // a value early must come back as the same text, so nothing of it can
        // break the table it is written into.
        let hostile = [
            "a\"b",
            "c\\d",
            "it's",
            "a\"b'c",
            "x\", evil = 1, y = \"",
            "pad\nbreak",
        ];
        let mut map = Map::new();
        map.insert(
            "firefox".to_string(),
            Value::Array(
                hostile
                    .iter()
                    .map(|text| Value::String(text.to_string()))
                    .collect::<Vec<_>>(),
            ),
        );
        let text = inline_table(&map);
        let parsed: toml::Table = toml::from_str(&format!("v = {text}")).expect("the text is TOML");
        assert_eq!(parsed.len(), 1, "{text}");
        let items = parsed["v"]["firefox"]
            .as_array()
            .expect("the list is an array");
        let back: Vec<String> = items
            .iter()
            .map(|item| item.as_str().expect("every item is text").to_string())
            .collect();
        assert_eq!(back, hostile, "{text}");
    }

    #[test]
    fn inline_table_round_trips_through_toml() {
        let mut map = Map::new();
        map.insert(
            "firefox".to_string(),
            Value::Object(Map::from_iter([("enabled".to_string(), Value::Bool(true))])),
        );
        map.insert(
            "folders".to_string(),
            Value::Object(Map::from_iter([
                (
                    "paths".to_string(),
                    Value::Array(vec![Value::String("~/n".to_string())]),
                ),
                ("max_files".to_string(), Value::from(50000)),
            ])),
        );
        let text = inline_table(&map);
        let parsed: toml::Table = toml::from_str(&format!("v = {text}")).expect("the text is TOML");
        let expected = toml::Table::from_iter([
            (
                "firefox".to_string(),
                toml::Value::Table(toml::Table::from_iter([(
                    "enabled".to_string(),
                    toml::Value::Boolean(true),
                )])),
            ),
            (
                "folders".to_string(),
                toml::Value::Table(toml::Table::from_iter([
                    (
                        "paths".to_string(),
                        toml::Value::Array(vec![toml::Value::String("~/n".to_string())]),
                    ),
                    ("max_files".to_string(), toml::Value::Integer(50000)),
                ])),
            ),
        ]);
        assert_eq!(parsed.get("v"), Some(&toml::Value::Table(expected)));
    }

    #[test]
    fn a_fingerprint_changes_with_the_stored_object() {
        let first = Map::from_iter([("enabled".to_string(), Value::Bool(true))]);
        let second = Map::from_iter([("enabled".to_string(), Value::Bool(false))]);
        assert_eq!(fingerprint(&first).len(), 64);
        assert_ne!(fingerprint(&first), fingerprint(&second));
        assert_eq!(fingerprint(&first), fingerprint(&first));
    }
}
