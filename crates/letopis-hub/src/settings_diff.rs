//! The settings change diff: what one logged change did to its
//! section, built in the hub from the stored `before`/`after` JSON. The raw JSON
//! never crosses the port: each side is wrapped as `{ <section>: <json> }`,
//! converted to TOML, masked with [`mask_secrets`](crate::settings_view::
//! mask_secrets) — so a literal in a secret field is `<literal hidden>` on both
//! sides and a literal-to-literal change shows no line for it — then flattened
//! into leaves. A side that cannot be converted (a JSON null) gives no lines for
//! that change. The pure [`diff`] compares the leaves' raw values; the shown
//! texts are cut to [`VALUE_CHARS`], and a difference the cut hides stands as
//! the part around the first differing character. The web page only renders the
//! [`DiffLine`]s; [`pending_count`] uses the same leaves to count the settings
//! changes waiting for a restart and answers the number alone.

use letopis_core::admin::{DiffLine, SettingsChangeDiff};
use letopis_core::settings::SettingsChange;
use serde_json::{Map, Value};

use crate::error::HubError;
use crate::settings::overlay_table;
use crate::settings_ops::quoted_segment;
use crate::settings_view::mask_secrets;

/// The most characters of a leaf value a diff line shows: a longer text is cut
/// to 119 characters and marked with `…`, so the text stays at [`VALUE_CHARS`].
const VALUE_CHARS: usize = 120;

/// One logged change as its diff lines: both sides masked, then
/// [`diff`]; the change's full 32-hex id and its lines, sorted by path. A side
/// that is present but cannot be converted (a JSON null) gives no lines for the
/// whole change (the module rule): the diff fails safe and shows nothing.
pub(crate) fn change_diff(change: &SettingsChange) -> SettingsChangeDiff {
    let before = masked(&change.section, change.before.as_ref());
    let after = masked(&change.section, change.after.as_ref());
    let unbuildable = change.before.as_ref().is_some_and(|_| before.is_none())
        || change.after.as_ref().is_some_and(|_| after.is_none());
    SettingsChangeDiff {
        id: change.id.simple().to_string(),
        lines: if unbuildable {
            Vec::new()
        } else {
            diff(before.as_ref(), after.as_ref())
        },
    }
}

/// Whether undoing this change needs a fresh step-up: when a side is present JSON that no TOML conversion
/// accepts — a null, so [`masked`] gives none — the diff cannot be built and
/// the guard fails closed (`true`, ask for the step-up); an absent side is
/// fine, it contributes no leaves. Otherwise any line whose path is
/// `plugins.<name>.enabled` (the shape check below, no word list).
pub(crate) fn change_needs_stepup(change: &SettingsChange) -> bool {
    let unbuildable = |value: Option<&serde_json::Value>| {
        value.is_some_and(|value| masked(&change.section, Some(value)).is_none())
    };
    if unbuildable(change.before.as_ref()) || unbuildable(change.after.as_ref()) {
        return true;
    }
    change_diff(change).lines.iter().any(plugin_enabled_leaf)
}

/// Whether a diff line's path is `plugins.<name>.enabled` (exactly three
/// segments, the first `plugins`, the last `enabled`): the shape check for the
/// undo step-up, with no word list.
fn plugin_enabled_leaf(line: &DiffLine) -> bool {
    let path = match line {
        DiffLine::Added { path, .. }
        | DiffLine::Removed { path, .. }
        | DiffLine::Changed { path, .. } => path,
    };
    let segments: Vec<&str> = path.split('.').collect();
    segments.len() == 3 && segments[0] == "plugins" && segments[2] == "enabled"
}

/// How many settings leaves wait for a restart: the number of
/// differing leaves between `loaded` — the sections the hub built its
/// configuration from at start — and `now`, the sections the store holds,
/// without the `collector` section (it needs no restart). Only the number ever leaves: the lines' values
/// stay in the comparison and the hub answers the count alone.
///
/// # Errors
///
/// [`HubError::Settings`] when a side cannot be converted to TOML (a null, a
/// non-object section): the read fails and the page shows no bar.
pub(crate) fn pending_count(
    loaded: &Map<String, Value>,
    now: &Map<String, Value>,
) -> Result<usize, HubError> {
    let lines = diff(Some(&section_table(loaded)?), Some(&section_table(now)?));
    Ok(lines.iter().filter(|line| !collector_leaf(line)).count())
}

/// The sections as one TOML value: the loader's own overlay conversion, so
/// both sides compare as the hub saw them.
fn section_table(sections: &Map<String, Value>) -> Result<toml::Value, HubError> {
    Ok(toml::Value::Table(overlay_table(sections)?))
}

/// Whether a diff line lies in the `collector` section: the path is the
/// section's own (an empty section) or starts with `collector.`. A section name
/// carries no dot, so it is never quoted and these checks are exact.
fn collector_leaf(line: &DiffLine) -> bool {
    let path = match line {
        DiffLine::Added { path, .. }
        | DiffLine::Removed { path, .. }
        | DiffLine::Changed { path, .. } => path,
    };
    path == "collector" || path.starts_with("collector.")
}

/// One side of a change as a masked TOML value: the section wrapped as
/// `{ <section>: <json> }`, converted (a JSON null fails — no lines for that
/// change), then masked. `None` when the section was absent or unconvertible.
fn masked(section: &str, value: Option<&serde_json::Value>) -> Option<toml::Value> {
    let value = value?;
    let wrapped = serde_json::json!({ section: value });
    let mut table = toml::Table::try_from(&wrapped).ok()?;
    mask_secrets(&mut table);
    Some(toml::Value::Table(table))
}

/// The diff of two section values: both flattened to dotted leaf paths (tables
/// recurse, an empty table, an array and a scalar stand as leaves; a segment
/// holding a dot is quoted), sorted by path; a leaf on one side only is
/// [`DiffLine::Added`] or [`DiffLine::Removed`], a leaf on both with different
/// raw values is [`DiffLine::Changed`]. The shown texts are cut to
/// [`VALUE_CHARS`]; when the two cut texts read the same — the difference
/// stands past the cut — the part around the first differing character stands
/// instead, each side starting with `…`.
pub(crate) fn diff(before: Option<&toml::Value>, after: Option<&toml::Value>) -> Vec<DiffLine> {
    let mut left = leaves(before);
    let mut right = leaves(after);
    // An empty table stands as a leaf only when the other side holds nothing
    // under that path: a table that shrank to empty keeps its leaves' lines,
    // never a line for the table itself.
    retain_empty_leaves(&mut left, &right);
    retain_empty_leaves(&mut right, &left);
    left.sort_by(|a, b| a.0.cmp(&b.0));
    right.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::new();
    let (mut l, mut r) = (0usize, 0usize);
    while l < left.len() || r < right.len() {
        match (left.get(l), right.get(r)) {
            (None, Some((path, value))) => {
                out.push(added(path, value));
                r += 1;
            }
            (Some((path, value)), None) => {
                out.push(removed(path, value));
                l += 1;
            }
            (Some((lp, lv)), Some((rp, rv))) if lp < rp => {
                out.push(removed(lp, lv));
                l += 1;
            }
            (Some((lp, lv)), Some((rp, rv))) if lp > rp => {
                out.push(added(rp, rv));
                r += 1;
            }
            (Some((lp, lv)), Some((_, rv))) => {
                if lv != rv {
                    let (from, to) = shown(lv, rv);
                    out.push(DiffLine::Changed {
                        path: lp.clone(),
                        from,
                        to,
                    });
                }
                l += 1;
                r += 1;
            }
            (None, None) => break,
        }
    }
    out
}

/// Drops an empty-table leaf when `other` holds leaves under that path: the
/// table shrank to empty on this side, and the leaves' own lines say so.
fn retain_empty_leaves(leaves: &mut Vec<(String, &toml::Value)>, other: &[(String, &toml::Value)]) {
    leaves.retain(|(path, value)| {
        let empty = matches!(value, toml::Value::Table(table) if table.is_empty());
        !empty
            || !other
                .iter()
                .any(|(other_path, _)| other_path.starts_with(&format!("{path}.")))
    });
}

fn added(path: &str, value: &toml::Value) -> DiffLine {
    DiffLine::Added {
        path: path.to_string(),
        value: shown_text(value),
    }
}

fn removed(path: &str, value: &toml::Value) -> DiffLine {
    DiffLine::Removed {
        path: path.to_string(),
        value: shown_text(value),
    }
}

/// Every leaf of `value` as `(dotted path, value)`: tables recurse, an empty
/// table, an array and a scalar stand as leaves. An empty table at the top
/// stands for no sections at all and gives no leaves; a nested empty table is
/// a leaf, `{}`.
fn leaves(value: Option<&toml::Value>) -> Vec<(String, &toml::Value)> {
    let mut out = Vec::new();
    match value {
        Some(toml::Value::Table(table)) if table.is_empty() => {}
        Some(value) => flatten(value, "", &mut out),
        None => {}
    }
    out
}

fn flatten<'a>(value: &'a toml::Value, prefix: &str, out: &mut Vec<(String, &'a toml::Value)>) {
    match value {
        toml::Value::Table(table) if !table.is_empty() => {
            for (key, inner) in table {
                let path = if prefix.is_empty() {
                    quoted_segment(key)
                } else {
                    format!("{prefix}.{}", quoted_segment(key))
                };
                flatten(inner, &path, out);
            }
        }
        other => out.push((prefix.to_string(), other)),
    }
}

/// The text a line shows for one value: the compact TOML, cut to
/// [`VALUE_CHARS`]; an empty table stands as `{}`.
fn shown_text(value: &toml::Value) -> String {
    match value {
        toml::Value::Table(table) if table.is_empty() => "{}".to_string(),
        other => cut(&other.to_string()),
    }
}

/// The pair of texts a Changed line shows: each side cut to [`VALUE_CHARS`],
/// and when the two cut texts read the same — the difference stands past the
/// cut — the part around the first differing character, each side starting
/// with `…`, never over [`VALUE_CHARS`].
fn shown(from: &toml::Value, to: &toml::Value) -> (String, String) {
    let (left, right) = (from.to_string(), to.to_string());
    let (cut_left, cut_right) = (cut(&left), cut(&right));
    if cut_left != cut_right {
        return (cut_left, cut_right);
    }
    let at = left
        .chars()
        .zip(right.chars())
        .position(|(a, b)| a != b)
        .unwrap_or(0);
    (window(&left, at), window(&right, at))
}

/// The part of `text` around the character at `at`: at most [`VALUE_CHARS`] - 1
/// characters with a leading `…` marking the cut, about half before the
/// difference.
fn window(text: &str, at: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = at.saturating_sub((VALUE_CHARS - 1) / 2);
    let end = (start + VALUE_CHARS - 1).min(chars.len());
    let mut out = String::from("…");
    out.extend(chars[start..end].iter().copied());
    out
}

/// The value's text cut to [`VALUE_CHARS`] characters: a longer text keeps its
/// first 119 characters and ends with `…`.
fn cut(text: &str) -> String {
    if text.chars().count() <= VALUE_CHARS {
        return text.to_string();
    }
    let mut head: String = text.chars().take(VALUE_CHARS - 1).collect();
    head.push('…');
    head
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn toml_of(text: &str) -> toml::Value {
        toml::Value::Table(text.parse::<toml::Table>().unwrap())
    }

    /// A leaf on one side only is added or removed; a leaf on both with
    /// different values is changed; the lines are sorted by path.
    #[test]
    fn added_removed_and_changed_leaves() {
        let before = toml_of("a = 1\nb = 2\n");
        let after = toml_of("b = 3\nc = 4\n");
        assert_eq!(
            diff(Some(&before), Some(&after)),
            vec![
                DiffLine::Removed {
                    path: "a".into(),
                    value: "1".into(),
                },
                DiffLine::Changed {
                    path: "b".into(),
                    from: "2".into(),
                    to: "3".into(),
                },
                DiffLine::Added {
                    path: "c".into(),
                    value: "4".into(),
                },
            ]
        );
    }

    /// A section created whole lists every leaf as added, nested tables
    /// included; removed whole lists them as removed.
    #[test]
    fn a_whole_section_created_lists_its_leaves() {
        let after = toml_of("x = 1\n[sub]\nz = 2\n");
        assert_eq!(
            diff(None, Some(&after)),
            vec![
                DiffLine::Added {
                    path: "sub.z".into(),
                    value: "2".into(),
                },
                DiffLine::Added {
                    path: "x".into(),
                    value: "1".into(),
                },
            ]
        );
        assert_eq!(
            diff(Some(&after), None),
            vec![
                DiffLine::Removed {
                    path: "sub.z".into(),
                    value: "2".into(),
                },
                DiffLine::Removed {
                    path: "x".into(),
                    value: "1".into(),
                },
            ]
        );
    }

    /// An array is one leaf, not a path per item: its text is the compact
    /// TOML array.
    #[test]
    fn arrays_are_leaves() {
        let before = toml_of("a = [1, 2]\n");
        let after = toml_of("a = [1, 2, 3]\n");
        assert_eq!(
            diff(Some(&before), Some(&after)),
            vec![DiffLine::Changed {
                path: "a".into(),
                from: "[1, 2]".into(),
                to: "[1, 2, 3]".into(),
            }]
        );
    }

    /// A value over [`VALUE_CHARS`] characters of TOML text is cut to exactly
    /// that many, ending with `…`; a value whose text is exactly the limit is
    /// kept whole. (The text carries the string's quotes.)
    #[test]
    fn long_values_are_cut_to_120() {
        let long: String = "x".repeat(200);
        let before = toml_of(&format!("a = \"{long}\"\n"));
        let lines = diff(None, Some(&before));
        let [DiffLine::Added { value, .. }] = lines.as_slice() else {
            panic!("one added leaf: {lines:?}");
        };
        assert_eq!(value.chars().count(), VALUE_CHARS);
        assert_eq!(value, &format!("\"{}…", "x".repeat(VALUE_CHARS - 2)));
        let exact: String = "y".repeat(VALUE_CHARS - 2);
        let before = toml_of(&format!("a = \"{exact}\"\n"));
        let lines = diff(None, Some(&before));
        let [DiffLine::Added { value, .. }] = lines.as_slice() else {
            panic!("one added leaf");
        };
        assert_eq!(value, &format!("\"{exact}\""));
    }

    /// Two equal sides give no lines; a section absent on both gives none.
    #[test]
    fn no_change_gives_no_lines() {
        let same = toml_of("a = 1\nb = [2]\n");
        assert!(diff(Some(&same), Some(&same)).is_empty());
        assert!(diff(None, None).is_empty());
    }

    /// The masked builder: a literal in a secret field reads `<literal
    /// hidden>` on both sides (a literal-to-literal change shows no line for
    /// it), a reference stays visible, and a JSON null gives no lines.
    #[test]
    fn masked_diffs_hide_secret_literals_and_refuse_nulls() {
        let change = |before: serde_json::Value, after: serde_json::Value| SettingsChange {
            id: uuid::Uuid::from_u128(1),
            section: "providers".into(),
            before: Some(before),
            after: Some(after),
            at: jiff::Timestamp::UNIX_EPOCH,
            by: "t".into(),
            undoes: None,
        };
        let hidden = change(
            json!({"qwen": {"api_key": "one"}}),
            json!({"qwen": {"api_key": "two", "model": "m"}}),
        );
        assert_eq!(
            change_diff(&hidden).lines,
            vec![DiffLine::Added {
                path: "providers.qwen.model".into(),
                value: "\"m\"".into(),
            }]
        );
        let referenced = change(
            json!({"qwen": {"api_key": "secret:main"}}),
            json!({"qwen": {"api_key": "secret:other"}}),
        );
        assert_eq!(
            change_diff(&referenced).lines,
            vec![DiffLine::Changed {
                path: "providers.qwen.api_key".into(),
                from: "\"secret:main\"".into(),
                to: "\"secret:other\"".into(),
            }]
        );
        let null = change(json!({"qwen": {"api_key": null}}), json!({"qwen": {}}));
        assert!(change_diff(&null).lines.is_empty());
    }

    /// A segment that holds a dot is quoted, with a quote or a backslash
    /// inside escaped as in TOML, so the printed path reads back
    /// unambiguously; every other segment prints as it is.
    #[test]
    fn dotted_segments_are_quoted() {
        let after = toml_of("[providers.\"q.small\"]\ntrusted = true\n");
        assert_eq!(
            diff(None, Some(&after)),
            vec![DiffLine::Added {
                path: "providers.\"q.small\".trusted".into(),
                value: "true".into(),
            }]
        );
        // One segment holding a quote, escaped as in TOML.
        let after = toml_of("[providers.\"a.\\\"b\"]\ntrusted = true\n");
        assert_eq!(
            diff(None, Some(&after)),
            vec![DiffLine::Added {
                path: "providers.\"a.\\\"b\".trusted".into(),
                value: "true".into(),
            }]
        );
        // One segment holding a backslash, escaped as in TOML.
        let after = toml_of("[providers.\"x\\\\y.z\"]\ntrusted = true\n");
        assert_eq!(
            diff(None, Some(&after)),
            vec![DiffLine::Added {
                path: "providers.\"x\\\\y.z\".trusted".into(),
                value: "true".into(),
            }]
        );
    }

    /// The `change` builder of the masked-diff tests: one logged change of the
    /// `providers` section between `before` and `after`.
    fn providers_change(before: serde_json::Value, after: serde_json::Value) -> SettingsChange {
        SettingsChange {
            id: uuid::Uuid::from_u128(2),
            section: "providers".into(),
            before: Some(before),
            after: Some(after),
            at: jiff::Timestamp::UNIX_EPOCH,
            by: "t".into(),
            undoes: None,
        }
    }

    /// 8.: a secret field holding an array, a table with
    ///    nested secrets, numbers, booleans or a bare boolean never shows its
    ///    text — every side masks to `<literal hidden>`, so the whole diff is
    ///    the one line for the visible `model` leaf and no `api_key` line may
    ///    appear, for a plain and a dotted provider name alike.
    #[test]
    fn an_array_or_table_in_a_secret_field_never_shows() {
        let model_line = |path: &str| {
            vec![DiffLine::Changed {
                path: path.into(),
                from: "\"m1\"".into(),
                to: "\"m2\"".into(),
            }]
        };
        let cases = [
            // Array before, table after, both holding sk- text.
            (
                providers_change(
                    json!({"qwen": {"api_key": ["sk-one", "sk-two"], "model": "m1"}}),
                    json!({"qwen": {
                        "api_key": {"nested": {"deep": "sk-three"}},
                        "model": "m2"
                    }}),
                ),
                model_line("providers.qwen.model"),
            ),
            // A number before; a table with a number, a boolean and sk- text after.
            (
                providers_change(
                    json!({"qwen": {"api_key": 42, "model": "m1"}}),
                    json!({"qwen": {
                        "api_key": {"n": 7, "b": true, "s": "sk-four"},
                        "model": "m2"
                    }}),
                ),
                model_line("providers.qwen.model"),
            ),
            // A dotted provider name masks too.
            (
                providers_change(
                    json!({"q.small": {"api_key": "sk-five", "model": "m1"}}),
                    json!({"q.small": {"api_key": ["sk-six"], "model": "m2"}}),
                ),
                model_line("providers.\"q.small\".model"),
            ),
            // A bare boolean before, a bare boolean after.
            (
                providers_change(
                    json!({"qwen": {"api_key": true, "model": "m1"}}),
                    json!({"qwen": {"api_key": false, "model": "m2"}}),
                ),
                model_line("providers.qwen.model"),
            ),
        ];
        for (case, expected) in &cases {
            let lines = change_diff(case).lines;
            assert_eq!(&lines, expected, "only the model leaf, no api_key line");
        }
    }

    /// Unsetting a secret shows one removed line holding only
    /// the hidden marker — the literal never shows, for a plain and a dotted
    /// provider name alike.
    #[test]
    fn unsetting_a_secret_shows_only_the_hidden_marker() {
        let hidden = providers_change(json!({"qwen": {"api_key": "sk-one"}}), json!({"qwen": {}}));
        assert_eq!(
            change_diff(&hidden).lines,
            vec![DiffLine::Removed {
                path: "providers.qwen.api_key".into(),
                value: "\"<literal hidden>\"".into(),
            }]
        );
        let dotted = providers_change(
            json!({"q.small": {"api_key": "sk-two"}}),
            json!({"q.small": {}}),
        );
        assert_eq!(
            change_diff(&dotted).lines,
            vec![DiffLine::Removed {
                path: "providers.\"q.small\".api_key".into(),
                value: "\"<literal hidden>\"".into(),
            }]
        );
    }

    /// The sections `json` holds as the map the hub carries.
    fn sections(value: serde_json::Value) -> Map<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    /// Two strings that differ only past the cut are
    /// one difference — the line shows the part around the first differing
    /// character, each side starting with `…` and never over the cap; the
    /// count says one.
    #[test]
    fn strings_differing_past_the_cut_show_the_part_around_it() {
        let long = "x".repeat(200);
        let before = toml_of(&format!("a = \"{long}\"\n"));
        let after = toml_of(&format!("a = \"{}y\"\n", "x".repeat(199)));
        let lines = diff(Some(&before), Some(&after));
        let [DiffLine::Changed { from, to, .. }] = lines.as_slice() else {
            panic!("one changed leaf: {lines:?}");
        };
        assert_ne!(from, to, "the shown texts differ");
        assert!(from.starts_with('…') && to.starts_with('…'), "{from} {to}");
        assert!(
            from.chars().count() <= VALUE_CHARS && to.chars().count() <= VALUE_CHARS,
            "{from} {to}"
        );
        let count = pending_count(
            &sections(json!({"a": {"x": &long}})),
            &sections(json!({"a": {"x": format!("{}y", "x".repeat(199))}})),
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    /// Two lists that differ only past the cut — one
    /// line, the shown texts differ, the count says one.
    #[test]
    fn lists_differing_past_the_cut_show_the_part_around_it() {
        let head: String = (1..=59)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let before = toml_of(&format!("a = [{head}, 60]\n"));
        let after = toml_of(&format!("a = [{head}, 1000]\n"));
        let lines = diff(Some(&before), Some(&after));
        let [DiffLine::Changed { from, to, .. }] = lines.as_slice() else {
            panic!("one changed leaf: {lines:?}");
        };
        assert_ne!(from, to, "the shown texts differ");
        assert!(from.starts_with('…') && to.starts_with('…'), "{from} {to}");
        assert!(to.contains("1000"), "{to}");
        let whole: Vec<i64> = (1..=60).collect();
        let changed: Vec<i64> = (1..=59).chain(std::iter::once(1000)).collect();
        let count = pending_count(
            &sections(json!({"a": {"x": whole}})),
            &sections(json!({"a": {"x": changed}})),
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    /// `1` → `"1"` — an integer to a string is a
    /// change, and the shown texts keep the TOML quoting.
    #[test]
    fn an_integer_to_a_string_is_a_change() {
        let lines = diff(Some(&toml_of("a = 1\n")), Some(&toml_of("a = \"1\"\n")));
        let [DiffLine::Changed { from, to, .. }] = lines.as_slice() else {
            panic!("one changed leaf: {lines:?}");
        };
        assert_eq!(from, "1");
        assert_eq!(to, "\"1\"");
    }

    /// An added empty table counts as one difference
    /// and stands as a line — `Added providers.x: {}` — and the count says
    /// one.
    #[test]
    fn an_empty_table_added_counts_as_one_line() {
        let lines = diff(None, Some(&toml_of("[providers.x]\n")));
        let [DiffLine::Added { path, value }] = lines.as_slice() else {
            panic!("one added leaf: {lines:?}");
        };
        assert_eq!(path, "providers.x");
        assert_eq!(value, "{}");
        let count = pending_count(
            &sections(json!({})),
            &sections(json!({"providers": {"x": {}}})),
        )
        .unwrap();
        assert_eq!(count, 1);
    }

    /// A secret literal to another literal — the
    /// history shows no line (both sides mask), but the count says one: the
    /// change waits for a restart like any other.
    #[test]
    fn a_secret_literal_change_counts_but_hides_in_the_history() {
        let change = providers_change(
            json!({"qwen": {"api_key": "sk-one"}}),
            json!({"qwen": {"api_key": "sk-two"}}),
        );
        assert!(
            change_diff(&change).lines.is_empty(),
            "the history shows no line"
        );
        let count = pending_count(
            &sections(json!({"providers": {"qwen": {"api_key": "sk-one"}}})),
            &sections(json!({"providers": {"qwen": {"api_key": "sk-two"}}})),
        )
        .unwrap();
        assert_eq!(count, 1);
    }
}
