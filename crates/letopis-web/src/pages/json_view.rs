//! The JSON leaves of the change-log pages: the detail lines a
//! `<details>` block shows, walked out of the op and before-image JSON. The
//! walk is structural only — paths, scalars — never a keyword table. Nulls and
//! empty values are skipped.

use serde_json::Value;

use crate::fmt;

/// How many characters of one detail value the pages show.
const VALUE_CHARS: usize = 200;

/// The leaf lines of `value` as `path: value` text — at most `max` of them,
/// plus how many leaf lines lie beyond the cap. Objects nest with `.`, arrays
/// with `[i]`; scalars print as their text. `null` values, empty strings, and
/// empty arrays and objects are skipped (they carry no
/// field the change set); `false` and `0` stay — they carry meaning. Every
/// value is cut to [`VALUE_CHARS`] characters with [`fmt::cut`].
pub fn json_leaves(value: &Value, max: usize) -> (Vec<String>, usize) {
    let mut leaves = Vec::new();
    collect(value, "", &mut leaves);
    let more = leaves.len().saturating_sub(max);
    leaves.truncate(max);
    (leaves, more)
}

/// Walks `value` depth first, appending one `path: value` line per scalar leaf.
/// Nulls and empty strings are skipped; empty arrays and objects recurse into
/// nothing and contribute no lines.
fn collect(value: &Value, path: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let nested = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                collect(child, &nested, out);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect(item, &format!("{path}[{index}]"), out);
            }
        }
        Value::Null => {}
        Value::String(text) if text.is_empty() => {}
        scalar => {
            let text = fmt::cut(&scalar_text(scalar), VALUE_CHARS);
            if path.is_empty() {
                out.push(text);
            } else {
                out.push(format!("{path}: {text}"));
            }
        }
    }
}

/// A scalar as its text: strings bare, numbers and booleans as written.
fn scalar_text(value: &Value) -> String {
    match value {
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        // Nulls never reach here (`collect` skips them); objects and arrays
        // never do either (`collect` recurses into them).
        Value::Null | Value::Object(_) | Value::Array(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_leaves_nests_objects_and_arrays() {
        let value = json!({"a": {"b": 1}, "c": [{"d": "x"}]});
        let (lines, more) = json_leaves(&value, 10);
        assert_eq!(more, 0);
        assert_eq!(lines, vec!["a.b: 1", "c[0].d: x"]);
    }

    #[test]
    fn json_leaves_stops_at_the_limit_and_counts_the_rest() {
        let value = json!({"a": 1, "b": 2, "c": 3});
        let (lines, more) = json_leaves(&value, 2);
        assert_eq!(lines, vec!["a: 1", "b: 2"]);
        assert_eq!(more, 1);
    }

    #[test]
    fn json_leaves_skips_nulls_and_empty_values_and_keeps_false_and_zero() {
        let value =
            json!({"n": null, "t": true, "f": false, "i": 0, "s": "hi", "e": "", "a": [], "o": {}});
        let (lines, more) = json_leaves(&value, 10);
        assert_eq!(more, 0);
        assert_eq!(lines, vec!["f: false", "i: 0", "s: hi", "t: true"]);
        // A nested null, empty string and empty container inside an array.
        let nested = json!({"x": [null, "", {}, []]});
        let (lines, more) = json_leaves(&nested, 10);
        assert_eq!(lines, Vec::<String>::new());
        assert_eq!(more, 0);
    }
}
