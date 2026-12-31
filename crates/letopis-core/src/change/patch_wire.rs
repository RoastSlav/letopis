//! The wire format of [`ItemPatch`]: the double-option fields
//! (`Option<Option<…>>` — url, price, strength, due, repeat, acquired, warranty_until,
//! waiting_on, project, person) must tell "unchanged" from "cleared". Plain serde cannot:
//! `None` and `Some(None)` both serialize to `null`, and the change log and proposals keep
//! the patch as JSON — so a cleared field came back "unchanged" on Postgres.
//!
//! The new format carries a marker (`"v": 2`): an unchanged double-option field is
//! omitted, a cleared one is `null`, a set one is its value. A patch without the marker
//! is an old row — already written before the fix — and reads the old way, where every
//! field was present and `null` meant unchanged; its lost clears cannot be recovered.
//!
//! The format is chosen by the marker's *presence*, never by trying
//! one reading and falling back to the other: a field that fails to parse is a real
//! error, and a marker that is not `2` is refused.

use super::ItemRef;
use super::draft::ItemPatch;
use crate::item::{ItemKind, ItemStatus, Provenance, Sensitivity, Strength, Topic};
use crate::repeat::Repeat;
use jiff::civil::{Date, Time};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The format marker new patches carry (`"v": 2`): it tells the double-option fields'
/// `null` (clear) from an old patch's `null` (unchanged).
const PATCH_FORMAT_V2: u8 = 2;

/// Deserializes one double-option field of the new format: the key
/// missing is handled by `default` (unchanged); `null` clears (`Some(None)`); a value
/// sets (`Some(Some(v))`).
fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    // The deserializer sees the value under the key (the missing case never reaches
    // here — `default` covers it): `null` → `None` → `Some(None)` (clear); a value →
    // `Some(v)` → `Some(Some(v))` (set).
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

impl Serialize for ItemPatch {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        // The marker first. Single-option fields are always written (`null` =
        // unchanged, as before — no ambiguity there); double-option fields are omitted
        // when `None` (unchanged), written `null` when `Some(None)` (clear) and the
        // value when `Some(Some(v))` (set).
        let mut out = serializer.serialize_struct("ItemPatch", 21)?;
        out.serialize_field("v", &PATCH_FORMAT_V2)?;
        out.serialize_field("kind", &self.kind)?;
        out.serialize_field("title", &self.title)?;
        out.serialize_field("body", &self.body)?;
        if self.url.is_some() {
            out.serialize_field("url", &self.url)?;
        }
        if self.price.is_some() {
            out.serialize_field("price", &self.price)?;
        }
        out.serialize_field("status", &self.status)?;
        if self.strength.is_some() {
            out.serialize_field("strength", &self.strength)?;
        }
        if self.due.is_some() {
            out.serialize_field("due", &self.due)?;
        }
        if self.due_time.is_some() {
            out.serialize_field("due_time", &self.due_time)?;
        }
        if self.acquired.is_some() {
            out.serialize_field("acquired", &self.acquired)?;
        }
        if self.warranty_until.is_some() {
            out.serialize_field("warranty_until", &self.warranty_until)?;
        }
        if self.repeat.is_some() {
            out.serialize_field("repeat", &self.repeat)?;
        }
        if self.waiting_on.is_some() {
            out.serialize_field("waiting_on", &self.waiting_on)?;
        }
        if self.project.is_some() {
            out.serialize_field("project", &self.project)?;
        }
        if self.person.is_some() {
            out.serialize_field("person", &self.person)?;
        }
        out.serialize_field("topics", &self.topics)?;
        out.serialize_field("aliases", &self.aliases)?;
        out.serialize_field("provenance", &self.provenance)?;
        out.serialize_field("dormant", &self.dormant)?;
        out.serialize_field("sensitivity", &self.sensitivity)?;
        out.end()
    }
}

impl<'de> Deserialize<'de> for ItemPatch {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // The format is chosen by the `"v"` key's presence, not by
        // trying one reading and falling back to the other: a field that fails to
        // parse is a real error, never a silent re-read the old way. The key can
        // appear anywhere in the object, so the entries are buffered first.
        let map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let version = match map.get("v") {
            // No marker: an old row — every field as written, `null` = unchanged.
            None => None,
            // The marker must be 2; any other value is a broken or unknown patch.
            Some(marker) => {
                let version = marker.as_u64().ok_or_else(|| {
                    D::Error::custom("the patch format marker `v` must be a number")
                })?;
                if version != u64::from(PATCH_FORMAT_V2) {
                    return Err(D::Error::custom(format!(
                        "unknown patch format v{version}; this build writes v{PATCH_FORMAT_V2}"
                    )));
                }
                Some(version)
            }
        };
        let wire = serde_json::Value::Object(map);
        if version.is_some() {
            // The new format: missing key = unchanged, `null` = clear, value = set.
            serde_json::from_value::<ItemPatchV2>(wire)
                .map(ItemPatchV2::into_patch)
                .map_err(|e| D::Error::custom(e.to_string()))
        } else {
            // The old format, read the old way.
            serde_json::from_value::<ItemPatchOld>(wire)
                .map(ItemPatchOld::into_patch)
                .map_err(|e| D::Error::custom(e.to_string()))
        }
    }
}

/// The new wire format: `v` = 2; a double-option field's key missing
/// is unchanged (`None`), `null` clears (`Some(None)`), a value sets (`Some(Some(v))`).
#[derive(Deserialize)]
struct ItemPatchV2 {
    #[allow(
        dead_code,
        reason = "the reader checks the marker before choosing this struct (round 4 fix 12), and the derive requires the field to be present; its value is not read again"
    )]
    v: u8,
    #[serde(default)]
    kind: Option<ItemKind>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    price: Option<Option<String>>,
    #[serde(default)]
    status: Option<ItemStatus>,
    #[serde(default, deserialize_with = "double_option")]
    strength: Option<Option<Strength>>,
    #[serde(default, deserialize_with = "double_option")]
    due: Option<Option<Date>>,
    #[serde(default, deserialize_with = "double_option")]
    due_time: Option<Option<Time>>,
    #[serde(default, deserialize_with = "double_option")]
    acquired: Option<Option<Date>>,
    #[serde(default, deserialize_with = "double_option")]
    warranty_until: Option<Option<Date>>,
    #[serde(default, deserialize_with = "double_option")]
    repeat: Option<Option<Repeat>>,
    #[serde(default, deserialize_with = "double_option")]
    waiting_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    project: Option<Option<ItemRef>>,
    #[serde(default, deserialize_with = "double_option")]
    person: Option<Option<ItemRef>>,
    #[serde(default)]
    topics: Option<Vec<Topic>>,
    #[serde(default)]
    aliases: Option<Vec<String>>,
    #[serde(default)]
    provenance: Option<Provenance>,
    #[serde(default)]
    dormant: Option<bool>,
    // Old rows never carried sensitivity: a missing key reads as unchanged.
    #[serde(default)]
    sensitivity: Option<Sensitivity>,
}

impl ItemPatchV2 {
    /// The domain patch.
    fn into_patch(self) -> ItemPatch {
        ItemPatch {
            kind: self.kind,
            title: self.title,
            body: self.body,
            url: self.url,
            price: self.price,
            status: self.status,
            strength: self.strength,
            due: self.due,
            due_time: self.due_time,
            acquired: self.acquired,
            warranty_until: self.warranty_until,
            repeat: self.repeat,
            waiting_on: self.waiting_on,
            aliases: self.aliases,
            project: self.project,
            person: self.person,
            topics: self.topics,
            provenance: self.provenance,
            dormant: self.dormant,
            sensitivity: self.sensitivity,
        }
    }
}

/// The old wire format (no marker), as old rows hold it:
/// every field was written and `null` meant unchanged — a `Some(None)` clear was lost
/// to `null` at write time and cannot be recovered.
#[derive(Deserialize)]
struct ItemPatchOld {
    #[serde(default)]
    kind: Option<ItemKind>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    url: Option<Option<String>>,
    #[serde(default)]
    price: Option<Option<String>>,
    #[serde(default)]
    status: Option<ItemStatus>,
    #[serde(default)]
    strength: Option<Option<Strength>>,
    #[serde(default)]
    due: Option<Option<Date>>,
    // Old rows never carried a time of day: a missing key reads as unchanged.
    #[serde(default)]
    due_time: Option<Option<Time>>,
    // Old rows never carried thing dates: a missing key reads as unchanged,
    // and an old `null` would too (the old way reads `null` as unchanged).
    #[serde(default)]
    acquired: Option<Option<Date>>,
    #[serde(default)]
    warranty_until: Option<Option<Date>>,
    // Old rows never carried a recurrence: a missing key reads as unchanged,
    // and an old `null` would too (the old way reads `null` as unchanged).
    #[serde(default)]
    repeat: Option<Option<Repeat>>,
    #[serde(default)]
    waiting_on: Option<Option<String>>,
    #[serde(default)]
    project: Option<Option<ItemRef>>,
    #[serde(default)]
    person: Option<Option<ItemRef>>,
    #[serde(default)]
    topics: Option<Vec<Topic>>,
    // Old rows never carried aliases: a missing key reads as unchanged.
    #[serde(default)]
    aliases: Option<Vec<String>>,
    #[serde(default)]
    provenance: Option<Provenance>,
    #[serde(default)]
    dormant: Option<bool>,
    // Old rows never carried sensitivity: a missing key reads as unchanged.
    #[serde(default)]
    sensitivity: Option<Sensitivity>,
}

impl ItemPatchOld {
    /// The domain patch: `null` reads as unchanged, the old way.
    fn into_patch(self) -> ItemPatch {
        ItemPatch {
            kind: self.kind,
            title: self.title,
            body: self.body,
            url: self.url,
            price: self.price,
            status: self.status,
            strength: self.strength,
            due: self.due,
            due_time: self.due_time,
            acquired: self.acquired,
            warranty_until: self.warranty_until,
            repeat: self.repeat,
            waiting_on: self.waiting_on,
            aliases: self.aliases,
            project: self.project,
            person: self.person,
            topics: self.topics,
            provenance: self.provenance,
            dormant: self.dormant,
            sensitivity: self.sensitivity,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ItemId;
    use serde_json::json;

    /// A due date used in the tests.
    fn due() -> Date {
        Date::new(2026, 12, 9).unwrap()
    }

    /// A time of day used in the tests.
    fn time() -> Time {
        Time::new(10, 0, 0, 0).unwrap()
    }

    /// A patch exercising every field: set, cleared and unchanged double-options, and
    /// every single-option field.
    fn full_patch() -> ItemPatch {
        ItemPatch {
            kind: Some(ItemKind::Intention),
            title: Some("Fix the welder pump".into()),
            body: Some("New body".into()),
            url: Some(Some("https://example.com".into())),
            price: Some(None),
            status: Some(ItemStatus::Scheduled),
            strength: Some(Some(Strength::Planned)),
            due: Some(Some(due())),
            due_time: Some(Some(time())),
            acquired: Some(Some("2024-05-01".parse().unwrap())),
            warranty_until: Some(None),
            repeat: Some(Some(crate::repeat::Repeat {
                rule: crate::repeat::RepeatRule::Yearly,
                end: None,
                lead_days: Some(14),
            })),
            waiting_on: Some(None),
            project: Some(Some(ItemRef::Existing(ItemId::new()))),
            person: Some(None),
            topics: Some(vec![Topic::parse("car").unwrap()]),
            aliases: Some(vec!["Vanya".into()]),
            provenance: Some(Provenance::Confirmed),
            dormant: Some(true),
            sensitivity: Some(Sensitivity::Sensitive),
        }
    }

    /// The new format round-trips every field: a set double-option comes back
    /// `Some(Some(v))`, a cleared one `Some(None)`, an unchanged one `None`.
    #[test]
    fn the_new_format_round_trips_every_field() {
        let patch = full_patch();
        let value = serde_json::to_value(&patch).unwrap();
        let back: ItemPatch = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(back, patch);
        // The shape: the marker, cleared fields as `null`, set fields as values, and
        // unchanged double-options omitted.
        assert_eq!(value["v"], json!(2));
        assert_eq!(value["price"], json!(null), "a cleared field is null");
        assert_eq!(value["waiting_on"], json!(null));
        assert_eq!(value["person"], json!(null));
        assert_eq!(value["url"], json!("https://example.com"));
        assert_eq!(value["due"], json!("2026-12-09"));
        assert_eq!(
            value["due_time"],
            json!("10:00:00"),
            "the time of day rides along"
        );
        assert_eq!(
            value["repeat"]["rule"],
            json!("yearly"),
            "the set repeat rides along"
        );
        assert_eq!(value["acquired"], json!("2024-05-01"));
        assert_eq!(
            value["warranty_until"],
            json!(null),
            "a cleared thing date is null"
        );
    }

    /// An empty patch writes the marker and the single-option fields (as before), and
    /// omits every double-option field: missing means unchanged.
    #[test]
    fn the_new_format_omits_unchanged_double_options() {
        let value = serde_json::to_value(ItemPatch::default()).unwrap();
        assert_eq!(value["v"], json!(2));
        for field in [
            "url",
            "price",
            "strength",
            "due",
            "due_time",
            "acquired",
            "warranty_until",
            "repeat",
            "waiting_on",
            "project",
            "person",
        ] {
            assert!(
                value.get(field).is_none(),
                "{field} is omitted when unchanged"
            );
        }
        let back: ItemPatch = serde_json::from_value(value).unwrap();
        assert_eq!(back, ItemPatch::default());
    }

    /// A cleared double-option field survives the new format —
    /// `null` in, `Some(None)` out (plain serde read it back as "unchanged").
    #[test]
    fn a_cleared_field_survives_the_new_format() {
        let patch = ItemPatch {
            project: Some(None),
            ..ItemPatch::default()
        };
        let value = serde_json::to_value(&patch).unwrap();
        assert_eq!(
            value["project"],
            json!(null),
            "the clear is written as null"
        );
        let back: ItemPatch = serde_json::from_value(value).unwrap();
        assert_eq!(back.project, Some(None), "the clear reads back as a clear");
    }

    /// An old patch (no marker, every field present, `null` double-options) reads the
    /// old way: `null` is unchanged, not a clear; its values still read.
    #[test]
    fn an_old_patch_reads_null_as_unchanged() {
        let value = json!({
            "kind": null,
            "title": "Old title",
            "body": null,
            "url": null,
            "price": null,
            "status": null,
            "strength": null,
            "due": null,
            "due_time": null,
            "acquired": null,
            "warranty_until": null,
            "repeat": null,
            "waiting_on": null,
            "project": null,
            "person": null,
            "topics": null,
            "provenance": null,
            "dormant": null,
            "sensitivity": null,
        });
        let back: ItemPatch = serde_json::from_value(value).unwrap();
        assert_eq!(back.title.as_deref(), Some("Old title"));
        assert_eq!(back.url, None, "null reads as unchanged, not cleared");
        assert_eq!(back.price, None);
        assert_eq!(back.strength, None);
        assert_eq!(back.due, None);
        assert_eq!(back.due_time, None, "an old patch never carried a time");
        assert_eq!(
            back.acquired, None,
            "an old patch never carried thing dates"
        );
        assert_eq!(back.warranty_until, None);
        assert_eq!(back.repeat, None, "an old patch never carried a repeat");
        assert_eq!(back.waiting_on, None);
        assert_eq!(back.project, None);
        assert_eq!(back.person, None);
    }

    /// A row written before `sensitivity` existed (no key, with or without the marker)
    /// reads it as unchanged.
    #[test]
    fn a_row_without_sensitivity_reads_it_as_unchanged() {
        for value in [json!({"title": "Old"}), json!({"v": 2, "title": "Old"})] {
            let back: ItemPatch = serde_json::from_value(value).unwrap();
            assert_eq!(back.sensitivity, None);
            assert_eq!(back.title.as_deref(), Some("Old"));
        }
    }

    /// A v2 patch with a bad field is a real error naming the problem —
    /// no silent fallback to the old reading (which would swallow it behind a generic
    /// "did not match any variant").
    #[test]
    fn a_v2_patch_with_a_bad_field_errors() {
        let value = json!({
            "v": 2,
            "title": "Fix the welder pump",
            "due": "not-a-date",
        });
        let err = serde_json::from_value::<ItemPatch>(value).unwrap_err();
        let message = err.to_string();
        assert!(
            !message.contains("any variant"),
            "the real parse error, not a fallback's generic one: {message}"
        );
        assert!(
            message.contains("parse") || message.contains("invalid type"),
            "the error names the real problem: {message}"
        );
    }

    /// The marker must be `2` — any other value is an unknown format,
    /// refused rather than guessed at.
    #[test]
    fn an_unknown_format_marker_errors() {
        for marker in [json!(3), json!("2"), json!(true)] {
            let value = json!({ "v": marker, "title": "Fix the welder pump" });
            let err = serde_json::from_value::<ItemPatch>(value).unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("format") || message.contains("number"),
                "the error names the marker problem: {message}"
            );
        }
    }
}
