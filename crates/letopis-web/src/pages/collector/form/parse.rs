//! Reading the posted form: [`parse_save`] — the client name and
//! the object of the fields the user set here — and the small readers the page's
//! own code uses for a refusal's card ([`posted_text`], [`posted_has`],
//! [`posted_mode`]).

use serde_json::{Map, Value};

use super::{
    FIELDS, FieldSpec, FormError, Kind, MAX_FILES, MAX_LIST_CHARS, MAX_LIST_ENTRIES, Mode,
};

/// Reads the posted form: the client name and the object of the fields the user
/// set here. A [`Kind::Bool`] field's one select answers `yes`, `no` or `local`
/// (the computer's own file); a list or a number carries a `<key>_mode` select
/// (`local` or `set`) and its value beside it, and only a field in [`Mode::Set`]
/// is written. A member whose fields are all local is left out, so an all-local
/// form gives an empty object — the save removes the client's section then.
///
/// # Errors
///
/// [`FormError::ClientName`] for a name that is not `[a-z0-9-]{1,40}`,
/// [`FormError::Field`] for a bool select that is none of `yes`, `no` or `local`,
/// for a `set` field whose value did not arrive, for a list over
/// [`MAX_LIST_ENTRIES`] lines or a line over [`MAX_LIST_CHARS`] characters, or for
/// a `max_files` that is not a whole number of 1 to [`MAX_FILES`].
pub fn parse_save(pairs: &[(String, String)]) -> Result<(String, Map<String, Value>), FormError> {
    let client = text_of(pairs, "client");
    if !client_name_ok(client) {
        return Err(FormError::ClientName);
    }
    let mut object: Map<String, Value> = Map::new();
    for spec in FIELDS {
        let value = match spec.kind {
            // Every field must arrive: a post that is not complete never changes
            // anything, so a missing yes/no or `_mode` is
            // refused like a missing value.
            Kind::Bool => match field_of(pairs, &spec.name()) {
                None => return Err(did_not_arrive(*spec)),
                Some("yes") => Value::Bool(true),
                Some("no") => Value::Bool(false),
                Some("local") => continue,
                Some(_) => return Err(bad_choice(*spec)),
            },
            Kind::List | Kind::Number => match field_of(pairs, &spec.mode_name()) {
                None => return Err(did_not_arrive(*spec)),
                Some("local") => continue,
                Some("set") => set_value(pairs, *spec)?,
                Some(_) => return Err(bad_mode(*spec)),
            },
        };
        let member = object
            .entry(spec.member.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(fields) = member.as_object_mut() {
            fields.insert(spec.key.to_string(), value);
        }
    }
    Ok((client.to_string(), object))
}

/// The value of a field whose mode says "set": a value that did not arrive is
/// refused, never read as empty — a hidden or dropped field must not empty an
/// exclusion list. Only a field that is present and empty
/// is `[]`.
///
/// # Errors
///
/// [`FormError::Field`] when the value field is missing, over
/// [`MAX_LIST_ENTRIES`] lines, over [`MAX_LIST_CHARS`] characters on one line, or
/// not a whole number of 1 to [`MAX_FILES`].
fn set_value(pairs: &[(String, String)], spec: FieldSpec) -> Result<Value, FormError> {
    if field_of(pairs, &spec.name()).is_none() {
        return Err(did_not_arrive(spec));
    }
    match spec.kind {
        Kind::List => Ok(Value::Array(
            lines(pairs, spec)?
                .into_iter()
                .map(Value::String)
                .collect::<Vec<_>>(),
        )),
        _ => Ok(Value::Number(number(pairs, spec)?.into())),
    }
}

/// The value of the first field named `name` in a posted form, or the empty text.
#[must_use]
pub fn posted_text(pairs: &[(String, String)], name: &str) -> String {
    text_of(pairs, name).to_string()
}

/// Whether a posted form carries the field `name` at all — a value that arrived,
/// empty or not (a missing value field is refused, an empty
/// one is a real empty list).
#[must_use]
pub fn posted_has(pairs: &[(String, String)], name: &str) -> bool {
    pairs.iter().any(|(key, _)| key.as_str() == name)
}

/// The mode a posted form names for `spec`.
#[must_use]
pub fn posted_mode(pairs: &[(String, String)], spec: FieldSpec) -> Mode {
    mode_of(pairs, spec)
}

/// Whether `name` is one this page writes: 1 to 40 characters of `[a-z0-9-]`.
pub fn client_name_ok(name: &str) -> bool {
    let count = name.chars().count();
    (1..=letopis_core::api_client::MAX_NAME_CHARS).contains(&count)
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The value of the first field named `name`, or the empty text.
fn text_of<'a>(pairs: &'a [(String, String)], name: &str) -> &'a str {
    field_of(pairs, name).unwrap_or("")
}

/// The value of the first field named `name`, or `None` when the form carries no
/// such field.
fn field_of<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(key, _)| key.as_str() == name)
        .map(|(_, value)| value.as_str())
}

/// The mode a field's posted `<key>_mode` names.
fn mode_of(pairs: &[(String, String)], spec: FieldSpec) -> Mode {
    Mode::from_posted(text_of(pairs, &spec.mode_name()))
}

/// The refusal for a field whose value did not arrive at all: the user reloads the page rather than saving an empty list by accident.
fn did_not_arrive(spec: FieldSpec) -> FormError {
    FormError::Field {
        field: spec.path(),
        message: format!(
            "{} ({}) did not arrive, reload the page",
            spec.label,
            spec.path()
        ),
    }
}

/// The refusal for a bool select that is none of `yes`, `no` or `local`.
fn bad_choice(spec: FieldSpec) -> FormError {
    FormError::Field {
        field: spec.path(),
        message: format!("{}: choose Yes, No or the computer's own file", spec.label),
    }
}

/// The refusal for a `_mode` select that is none of `local` or `set`.
fn bad_mode(spec: FieldSpec) -> FormError {
    FormError::Field {
        field: spec.path(),
        message: format!("{}: choose the computer's own file or Set here", spec.label),
    }
}

/// A list field's lines: trimmed, blank ones dropped, at most [`MAX_LIST_ENTRIES`]
/// of at most [`MAX_LIST_CHARS`] characters each.
///
/// # Errors
///
/// [`FormError::Field`] naming the field for a line over [`MAX_LIST_CHARS`]
/// characters or more than [`MAX_LIST_ENTRIES`] of them.
fn lines(pairs: &[(String, String)], spec: FieldSpec) -> Result<Vec<String>, FormError> {
    let mut out = Vec::new();
    for line in text_of(pairs, &spec.name()).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_LIST_CHARS {
            return Err(too_long_line(spec));
        }
        out.push(trimmed.to_string());
    }
    if out.len() > MAX_LIST_ENTRIES {
        return Err(too_many_lines(spec));
    }
    Ok(out)
}

/// A number field's value: a whole number of 1 to [`MAX_FILES`].
///
/// # Errors
///
/// [`FormError::Field`] naming the field when the text is not a whole number or
/// is out of that range.
fn number(pairs: &[(String, String)], spec: FieldSpec) -> Result<i64, FormError> {
    let text = text_of(pairs, &spec.name()).trim();
    let count = text.parse::<i64>().map_err(|_| FormError::Field {
        field: spec.path(),
        message: format!("{}: a whole number, like 50000", spec.label),
    })?;
    if !(1..=MAX_FILES).contains(&count) {
        return Err(FormError::Field {
            field: spec.path(),
            message: format!("{}: from 1 to {MAX_FILES}", spec.label),
        });
    }
    Ok(count)
}

/// The refusal for a line over [`MAX_LIST_CHARS`] characters.
fn too_long_line(spec: FieldSpec) -> FormError {
    FormError::Field {
        field: spec.path(),
        message: format!(
            "{}: at most {MAX_LIST_CHARS} characters on one line",
            spec.label
        ),
    }
}

/// The refusal for more than [`MAX_LIST_ENTRIES`] lines.
fn too_many_lines(spec: FieldSpec) -> FormError {
    FormError::Field {
        field: spec.path(),
        message: format!("{}: at most {MAX_LIST_ENTRIES} lines", spec.label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One posted field pair.
    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    /// A complete post for `client`: every field of [`FIELDS`] present — the
    /// yes/no selects and the modes on "the computer's own file", the values empty
    /// — then `overrides` on top; `None` takes a field out (a post that is not complete never changes anything).
    fn complete(client: &str, overrides: &[(&str, Option<&str>)]) -> Vec<(String, String)> {
        let mut fields = vec![pair("client", client)];
        for spec in FIELDS {
            match spec.kind {
                Kind::Bool => fields.push(pair(&spec.name(), "local")),
                _ => {
                    fields.push(pair(&spec.mode_name(), "local"));
                    fields.push(pair(&spec.name(), ""));
                }
            }
        }
        for (name, value) in overrides {
            let Some(at) = fields.iter().position(|(key, _)| key == name) else {
                if let Some(value) = value {
                    fields.push(pair(name, value));
                }
                continue;
            };
            match value {
                Some(value) => fields[at].1 = value.to_string(),
                None => {
                    fields.remove(at);
                }
            }
        }
        fields
    }

    #[test]
    fn only_fields_in_set_mode_are_written() {
        let pairs = complete(
            "laptop",
            &[
                ("firefox_enabled", Some("yes")),
                ("firefox_exclude_hosts_mode", Some("local")),
                ("firefox_exclude_hosts", Some("bank.bg")),
                ("folders_paths_mode", Some("set")),
                ("folders_paths", Some("~/notes\n\n~/Documents")),
                ("folders_max_files_mode", Some("local")),
                ("folders_max_files", Some("7")),
            ],
        );
        let (name, object) = parse_save(&pairs).expect("the form is usable");
        assert_eq!(name, "laptop");
        assert_eq!(
            serde_json::to_value(&object).unwrap(),
            serde_json::json!({
                "firefox": { "enabled": true },
                "folders": { "paths": ["~/notes", "~/Documents"] }
            })
        );
    }

    #[test]
    fn a_field_that_did_not_arrive_is_refused() {
        // The yes/no select left out.
        let pairs = complete("laptop", &[("firefox_enabled", None)]);
        assert_eq!(
            parse_save(&pairs),
            Err(FormError::Field {
                field: "firefox.enabled".to_string(),
                message: "Read Firefox history (firefox.enabled) did not arrive, reload the page"
                    .to_string()
            })
        );
        // The `_mode` select left out.
        let pairs = complete("laptop", &[("folders_paths_mode", None)]);
        assert_eq!(
            parse_save(&pairs),
            Err(FormError::Field {
                field: "folders.paths".to_string(),
                message: "Folders to read (folders.paths) did not arrive, reload the page"
                    .to_string()
            })
        );
        // A mode that is neither of the two.
        let pairs = complete("laptop", &[("folders_paths_mode", Some("maybe"))]);
        assert_eq!(
            parse_save(&pairs),
            Err(FormError::Field {
                field: "folders.paths".to_string(),
                message: "Folders to read: choose the computer's own file or Set here".to_string()
            })
        );
    }

    #[test]
    fn a_bool_field_takes_one_of_three_answers() {
        for (posted, expected) in [("yes", true), ("no", false)] {
            let pairs = complete("laptop", &[("firefox_enabled", Some(posted))]);
            let (_, object) = parse_save(&pairs).expect("the answer is one of the three");
            assert_eq!(
                object["firefox"]["enabled"],
                serde_json::json!(expected),
                "{posted}"
            );
        }
        let pairs = complete("laptop", &[("firefox_enabled", Some("local"))]);
        let (_, object) = parse_save(&pairs).expect("the computer's own file is one of the three");
        assert!(object.is_empty(), "{object:?}");
        for posted in ["true", "false", "maybe", ""] {
            let pairs = complete("laptop", &[("firefox_enabled", Some(posted))]);
            let error = parse_save(&pairs).expect_err("the answer is none of the three");
            assert_eq!(
                error,
                FormError::Field {
                    field: "firefox.enabled".to_string(),
                    message: "Read Firefox history: choose Yes, No or the computer's own file"
                        .to_string()
                },
                "{posted}"
            );
        }
    }

    #[test]
    fn an_empty_client_object_means_remove() {
        let pairs = complete("laptop", &[]);
        let (_, object) = parse_save(&pairs).expect("an all-local form is usable");
        assert!(object.is_empty(), "{object:?}");
    }

    #[test]
    fn lists_are_trimmed_and_blank_lines_dropped() {
        let pairs = complete(
            "laptop",
            &[
                ("folders_paths_mode", Some("set")),
                ("folders_paths", Some("  ~/notes \n\n   \n~/Documents\n")),
            ],
        );
        let (_, object) = parse_save(&pairs).expect("the form is usable");
        assert_eq!(
            object["folders"]["paths"],
            serde_json::json!(["~/notes", "~/Documents"])
        );
    }

    #[test]
    fn list_and_number_limits_are_enforced() {
        let many: String = (1..=201)
            .map(|n| format!("h{n}.bg"))
            .collect::<Vec<_>>()
            .join("\n");
        let pairs = complete(
            "laptop",
            &[
                ("firefox_exclude_hosts_mode", Some("set")),
                ("firefox_exclude_hosts", Some(&many)),
            ],
        );
        let error = parse_save(&pairs).expect_err("201 lines are too many");
        assert_eq!(
            error,
            FormError::Field {
                field: "firefox.exclude_hosts".to_string(),
                message: "Never send these sites: at most 200 lines".to_string()
            }
        );

        let long = "x".repeat(501);
        let pairs = complete(
            "laptop",
            &[
                ("folders_paths_mode", Some("set")),
                ("folders_paths", Some(&long)),
            ],
        );
        let error = parse_save(&pairs).expect_err("a 501-character line is too long");
        assert_eq!(
            error,
            FormError::Field {
                field: "folders.paths".to_string(),
                message: "Folders to read: at most 500 characters on one line".to_string()
            }
        );

        for value in ["0", "10000001", "many"] {
            let pairs = complete(
                "laptop",
                &[
                    ("folders_max_files_mode", Some("set")),
                    ("folders_max_files", Some(value)),
                ],
            );
            let error = parse_save(&pairs).expect_err("max_files is refused");
            assert!(
                matches!(&error, FormError::Field { field, .. } if field == "folders.max_files"),
                "{error:?}"
            );
        }
    }

    #[test]
    fn a_bad_client_name_is_refused() {
        for name in ["Laptop", "../x", &"a".repeat(41), ""] {
            let pairs = complete(name, &[("firefox_enabled", Some("yes"))]);
            assert_eq!(parse_save(&pairs), Err(FormError::ClientName), "{name:?}");
        }
    }
}
