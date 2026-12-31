//! What a change row touched and how an undo writes it back field-wise: the
//! op is replayed on the row's before-image, both items are serialized to JSON objects
//! and the keys whose values differ are what the change touched — derived fields
//! (`due_time`, status, dormant, sensitivity) included, because the same replay made
//! them. Reverting sets those keys from `new` to `old`; re-applying sets them from
//! `old` to `new`. Only the touched keys of the current item are written; everything
//! else stays. One copy, so the two stores cannot drift apart.
//!
//! Pages follow the same rule: [`page_touched`] replays an `UpdatePage` op on
//! the row's before-image and [`page_write`] writes only the touched page keys — the
//! version is never restored and the sensitivity never lowered.
//!
//! The item side is [`items`] and the page side [`pages`] (R7): the shared diff type,
//! the time truncation and the row report live here.

mod items;
mod pages;

pub use items::*;
pub use pages::*;

use serde_json::Value;

use super::ChangeRecord;
use crate::error::LaterChange;

// Only the tests below need these; the item and page sides import what they use.
#[cfg(test)]
use crate::change::ChangeOp;
#[cfg(test)]
use crate::error::StoreError;
#[cfg(test)]
use crate::ids::PageId;
#[cfg(test)]
use crate::item::{Item, ItemStatus, Provenance};
#[cfg(test)]
use crate::pages::PageState;
#[cfg(test)]
use jiff::Timestamp;
#[cfg(test)]
use serde_json::json;

/// A key a change row touched: the value before the change (`old`) and after it (`new`).
#[derive(Debug, Clone, PartialEq)]
pub struct Diff {
    /// The item field's name, as the item serializes it.
    pub key: String,
    /// The value before the change.
    pub old: Value,
    /// The value after the change.
    pub new: Value,
}

/// A timestamp as the database keeps it: microseconds. The op's JSON
/// holds whatever the clock gave — nanoseconds on a real refresh — and the columns hold
/// microseconds, so every comparison truncates both sides to what they can agree on.
pub(crate) fn truncate_ts(t: jiff::Timestamp) -> jiff::Timestamp {
    let micros = t.as_microsecond();
    jiff::Timestamp::from_nanosecond(i128::from(micros) * 1_000).unwrap_or(t)
}

/// A time of day as the database keeps it: microseconds.
pub(crate) fn truncate_time(t: jiff::civil::Time) -> jiff::civil::Time {
    let nanos = t.subsec_nanosecond() / 1_000 * 1_000;
    jiff::civil::Time::new(t.hour(), t.minute(), t.second(), nanos).unwrap_or(t)
}

/// The newest row, by `(at, id)`.
pub(crate) fn newest<'a>(
    rows: impl IntoIterator<Item = &'a ChangeRecord>,
) -> Option<&'a ChangeRecord> {
    rows.into_iter()
        .max_by(|a, b| (a.at, a.id).cmp(&(b.at, b.id)))
}

/// The block report for a later standing change row.
pub(crate) fn as_later(row: &ChangeRecord) -> LaterChange {
    LaterChange {
        run: row.run,
        kind: row.run_kind,
        at: row.at,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::{ItemDraft, ItemPatch, RunKind};
    use crate::ids::{ChangeId, ItemId, RunId};
    use crate::item::{ItemKind, Origin, Sensitivity};
    use jiff::civil::{Date, Time};

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// A plain task, as filed.
    fn item() -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Task,
            title: "Call the dentist".into(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemStatus::Open,
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Extracted,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: ts("2026-12-08T10:00:00Z"),
            updated_at: ts("2026-12-08T10:00:00Z"),
        }
    }

    /// A change-log row for `op` on `before`'s item, applied at `at`.
    fn record(op: ChangeOp, before: Option<&Item>, at: &str) -> ChangeRecord {
        ChangeRecord {
            id: ChangeId::new(),
            run: RunId::new(),
            run_kind: RunKind::Check,
            capture: None,
            item: before.map(|i| i.id),
            collection: None,
            page: None,
            op,
            before: before.map(|i| serde_json::to_value(i).unwrap()),
            at: ts(at),
            undone_at: None,
            undoes_change: None,
        }
    }

    /// The touched keys carry the derived fields: clearing the anchor clears the time
    /// with it, and dormant and sensitivity ride in the same diff. The bookkeeping keys
    /// stay out.
    #[test]
    fn the_touched_keys_include_derived_fields() {
        let mut before = item();
        before.due = Some(Date::new(2026, 12, 9).unwrap());
        before.due_time = Some(Time::new(10, 30, 0, 0).unwrap());
        let patch = ItemPatch {
            due: Some(None),
            dormant: Some(true),
            sensitivity: Some(Sensitivity::Sensitive),
            ..ItemPatch::default()
        };
        let row = record(
            ChangeOp::Update {
                id: before.id,
                patch,
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T11:00:00Z",
        );
        let diffs = touched(&row).unwrap();
        let keys: Vec<&str> = diffs.iter().map(|d| d.key.as_str()).collect();
        assert!(keys.contains(&"due"), "{keys:?}");
        assert!(
            keys.contains(&"due_time"),
            "the cleared time is derived: {keys:?}"
        );
        assert!(keys.contains(&"dormant"), "{keys:?}");
        assert!(keys.contains(&"sensitivity"), "{keys:?}");
        assert!(!keys.contains(&"title"), "{keys:?}");
        assert!(
            !keys.contains(&"id") && !keys.contains(&"captures"),
            "{keys:?}"
        );
        assert!(
            !keys.contains(&"created_at") && !keys.contains(&"updated_at"),
            "{keys:?}"
        );
        let due = diffs.iter().find(|d| d.key == "due").unwrap();
        assert_eq!(due.old, json!("2026-12-09"));
        assert_eq!(due.new, Value::Null);
        let time = diffs.iter().find(|d| d.key == "due_time").unwrap();
        assert_eq!(time.new, Value::Null, "the replay cleared the time");
    }

    /// A create touches only status: removed comes back, the created status goes out.
    #[test]
    fn a_create_touches_only_status() {
        let row = record(
            ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Task, "Buy a telescope"),
                reason: "x".into(),
            },
            None,
            "2026-12-08T10:00:00Z",
        );
        let diffs = touched(&row).unwrap();
        assert_eq!(diffs.len(), 1, "{diffs:?}");
        assert_eq!(diffs[0].key, "status");
        assert_eq!(diffs[0].old, json!("removed"));
        assert_eq!(diffs[0].new, json!("open"), "the kind's default");
    }

    /// The write plan: reverting sets the touched keys from `new` to `old`, bumps
    /// `updated_at` at the undo time, and a current `Confirmed` provenance stays under
    /// a later standing change.
    #[test]
    fn the_write_sets_the_old_values_and_keeps_a_confirmed_provenance() {
        let mut current = item();
        current.title = "Call on Monday".into();
        current.provenance = Provenance::Confirmed;
        current.updated_at = ts("2026-12-08T11:00:00Z");
        let before = item();
        let row = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    title: Some("Call on Monday".into()),
                    provenance: Some(Provenance::Confirmed),
                    ..ItemPatch::default()
                },
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T11:00:00Z",
        );
        let later = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    body: Some("asks for Monday".into()),
                    ..ItemPatch::default()
                },
                reason: "y".into(),
            },
            Some(&before),
            "2026-12-08T12:00:00Z",
        );
        let write = write(&row, &current, true, &[later], ts("2026-12-08T13:00:00Z"))
            .unwrap()
            .expect("the title key changes");
        assert_eq!(write.title, "Call the dentist");
        assert_eq!(
            write.provenance,
            Provenance::Confirmed,
            "the confirmed stays"
        );
        assert_eq!(write.updated_at, ts("2026-12-08T13:00:00Z"));
    }

    /// A touched field that holds a value the undo never left blocks (check 2), naming
    /// no later change.
    #[test]
    fn a_field_the_undo_never_left_blocks() {
        let mut current = item();
        current.title = "Call Ivan instead".into();
        let before = item();
        let row = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    title: Some("Call on Monday".into()),
                    ..ItemPatch::default()
                },
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T11:00:00Z",
        );
        let err = write(&row, &current, true, &[], ts("2026-12-08T12:00:00Z")).unwrap_err();
        let StoreError::Changed { detail, later } = &err else {
            panic!("a field the undo never left blocks: {err:?}");
        };
        assert!(detail.contains(&current.id.to_string()), "{detail}");
        assert_eq!(*later, None, "no later change to name");
    }

    /// Both protection keys: with a later standing change (`protect`), a current
    /// `Sensitive` / `Confirmed` stays; without one, the value being set is written.
    #[test]
    fn the_protected_keys_stay_only_under_a_later_change() {
        let mut current = item();
        current.sensitivity = Sensitivity::Sensitive;
        current.provenance = Provenance::Confirmed;
        let before = item();
        let row = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    sensitivity: Some(Sensitivity::Sensitive),
                    provenance: Some(Provenance::Confirmed),
                    ..ItemPatch::default()
                },
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T11:00:00Z",
        );
        // Without a later standing change, the value being set is written.
        let written = write(&row, &current, true, &[], ts("2026-12-08T12:00:00Z"))
            .unwrap()
            .expect("both protected keys are written");
        assert_eq!(written.sensitivity, Sensitivity::Normal);
        assert_eq!(written.provenance, Provenance::Extracted);
        // With one, a current `Sensitive` / `Confirmed` stays as it is.
        let later = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    body: Some("asks for Monday".into()),
                    ..ItemPatch::default()
                },
                reason: "y".into(),
            },
            Some(&before),
            "2026-12-08T11:30:00Z",
        );
        assert!(
            write(&row, &current, true, &[later], ts("2026-12-08T12:00:00Z"))
                .unwrap()
                .is_none(),
            "both stay under the later change"
        );
    }

    /// Check 3: a later change made the restored combination impossible — the written
    /// item fails `Item::validate`, and the block names the later change.
    #[test]
    fn a_restored_combination_that_does_not_validate_blocks() {
        let mut current = item();
        current.kind = ItemKind::Event;
        current.status = ItemStatus::Removed;
        let mut before = item();
        before.kind = ItemKind::Task;
        before.status = ItemStatus::Done;
        // r: status Done→Removed (valid for Task); later: kind Task→Event (valid with
        // Removed). Undoing r restores status Done on the Event: no such status.
        let row = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    status: Some(ItemStatus::Removed),
                    ..ItemPatch::default()
                },
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T11:00:00Z",
        );
        let later = record(
            ChangeOp::Update {
                id: current.id,
                patch: ItemPatch {
                    kind: Some(ItemKind::Event),
                    ..ItemPatch::default()
                },
                reason: "y".into(),
            },
            Some(&before),
            "2026-12-08T12:00:00Z",
        );
        let expected_run = later.run;
        let err = write(&row, &current, true, &[later], ts("2026-12-08T13:00:00Z")).unwrap_err();
        let StoreError::Changed {
            detail,
            later: Some(l),
        } = &err
        else {
            panic!("check 3 blocks: {err:?}");
        };
        assert!(detail.contains(&current.id.to_string()), "{detail}");
        assert_eq!(l.run, expected_run, "the later change is named");
    }

    /// The database keeps microseconds: the truncation drops the finer fraction and
    /// keeps the rest, so an op value and a column value can agree.
    #[test]
    fn the_truncation_keeps_what_the_columns_keep() {
        assert_eq!(
            truncate_ts(ts("2026-12-08T14:00:00.123456789Z")),
            ts("2026-12-08T14:00:00.123456Z")
        );
        assert_eq!(
            truncate_time(jiff::civil::Time::new(10, 30, 15, 123_456_789).unwrap()),
            jiff::civil::Time::new(10, 30, 15, 123_456_000).unwrap()
        );
    }

    /// A page state for the replay tests: version 1, unarchived, never refreshed.
    fn page_state(sections: Vec<crate::pages::PageSection>, sensitivity: Sensitivity) -> PageState {
        PageState {
            question: "What is waiting on money?".to_string(),
            scope: crate::pages::PageScope::Me,
            built_in: None,
            sections,
            sensitivity,
            archived: false,
            archived_by: None,
            refreshed_at: None,
            version: 1,
            created_at: ts("2026-12-08T10:00:00Z"),
            updated_at: ts("2026-12-08T10:00:00Z"),
        }
    }

    /// One section with one block, for the page tests.
    fn page_section() -> crate::pages::PageSection {
        crate::pages::PageSection {
            name: "Likes".to_string(),
            blocks: vec![crate::pages::PageBlock::new("x", vec![ItemId::new()])],
        }
    }

    /// A change-log row for an `UpdatePage` op on `before`.
    fn page_record(op: ChangeOp, before: &PageState, at: &str) -> ChangeRecord {
        ChangeRecord {
            id: ChangeId::new(),
            run: RunId::new(),
            run_kind: RunKind::Page,
            capture: None,
            item: None,
            collection: None,
            page: None,
            op,
            before: serde_json::to_value(before).ok(),
            at: ts(at),
            undone_at: None,
            undoes_change: None,
        }
    }

    /// The replay finds the five keys the op can change, `archived_by` derived as the
    /// apply derives it (a `Page` run archives: the dream's).
    #[test]
    fn page_touched_finds_the_changed_keys() {
        let before = page_state(Vec::new(), Sensitivity::Normal);
        let op = ChangeOp::UpdatePage {
            id: PageId::new(),
            question: Some("What waits on money?".to_string()),
            sections: vec![page_section()],
            sensitivity: Sensitivity::Normal,
            archived: true,
            refreshed_at: Some(ts("2026-12-08T11:00:00Z")),
            reason: "refreshed".to_string(),
        };
        let diffs = page_touched(&page_record(op, &before, "2026-12-08T11:00:00Z")).unwrap();
        let keys: Vec<&str> = diffs.iter().map(|d| d.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "question",
                "sections",
                "archived",
                "archived_by",
                "refreshed_at"
            ],
            "{keys:?}"
        );
        let by = diffs.iter().find(|d| d.key == "archived_by").unwrap();
        assert_eq!(by.new, json!("dream"), "a page run archives: the dream's");
    }

    /// The write: reverting takes the touched keys back, the sensitivity stays at the
    /// stricter of the two and the version moves up — never back.
    #[test]
    fn page_write_never_lowers_the_sensitivity_or_the_version() {
        let before = page_state(Vec::new(), Sensitivity::Normal);
        let section = page_section();
        let op = ChangeOp::UpdatePage {
            id: PageId::new(),
            question: None,
            sections: vec![section.clone()],
            sensitivity: Sensitivity::Sensitive,
            archived: false,
            refreshed_at: Some(ts("2026-12-08T11:00:00Z")),
            reason: "x".to_string(),
        };
        let row = page_record(op, &before, "2026-12-08T11:00:00Z");
        let mut current = page_state(vec![section], Sensitivity::Sensitive);
        current.refreshed_at = Some(ts("2026-12-08T11:00:00Z"));
        current.version = 2;
        let written = page_write(
            PageId::new(),
            &row,
            &current,
            true,
            &[],
            ts("2026-12-08T12:00:00Z"),
        )
        .unwrap()
        .expect("the sections revert");
        assert_eq!(
            written.sensitivity,
            Sensitivity::Sensitive,
            "the level never lowers"
        );
        assert_eq!(written.version, 3, "the version moves up");
        assert!(written.sections.is_empty(), "the sections revert");
        assert_eq!(written.refreshed_at, None, "the refresh time reverts");
    }

    /// A later standing change of the page that touched the same key blocks, and the
    /// newest one is named.
    #[test]
    fn page_write_is_blocked_by_a_later_change_to_the_same_key() {
        let before = page_state(Vec::new(), Sensitivity::Normal);
        let row = page_record(
            ChangeOp::UpdatePage {
                id: PageId::new(),
                question: None,
                sections: vec![page_section()],
                sensitivity: Sensitivity::Normal,
                archived: false,
                refreshed_at: None,
                reason: "first".to_string(),
            },
            &before,
            "2026-12-08T11:00:00Z",
        );
        let mut later_before = page_state(vec![page_section()], Sensitivity::Normal);
        later_before.version = 2;
        let later = page_record(
            ChangeOp::UpdatePage {
                id: PageId::new(),
                question: None,
                sections: Vec::new(),
                sensitivity: Sensitivity::Normal,
                archived: false,
                refreshed_at: None,
                reason: "second".to_string(),
            },
            &later_before,
            "2026-12-08T12:00:00Z",
        );
        let current = page_state(vec![page_section()], Sensitivity::Normal);
        let err = page_write(
            PageId::new(),
            &row,
            &current,
            true,
            std::slice::from_ref(&later),
            ts("2026-12-08T13:00:00Z"),
        )
        .unwrap_err();
        let StoreError::Changed { later: Some(l), .. } = &err else {
            panic!("the same key blocks: {err:?}");
        };
        assert_eq!(l.run, later.run, "the later change is named");
    }

    /// The old-image rule without a database: a before-image written
    /// before the field — the key absent — gives the undo the image's `updated_at`,
    /// not the put-aside time and not the undo's time.
    #[test]
    fn an_old_image_without_the_field_gives_the_images_updated_at() {
        let mut before = item();
        before.dormant = true;
        before.dormant_since = Some(ts("2026-12-08T10:30:00Z"));
        before.updated_at = ts("2026-12-08T11:30:00Z");
        let mut row = record(
            ChangeOp::Update {
                id: before.id,
                patch: ItemPatch {
                    dormant: Some(false),
                    ..ItemPatch::default()
                },
                reason: "x".into(),
            },
            Some(&before),
            "2026-12-08T12:00:00Z",
        );
        // What an older build left: the image without the field.
        row.before
            .as_mut()
            .expect("the row has an image")
            .as_object_mut()
            .expect("the image is an object")
            .remove("dormant_since");
        let mut current = item();
        current.updated_at = ts("2026-12-08T12:00:00Z");
        let write = write(&row, &current, true, &[], ts("2026-12-08T13:00:00Z"))
            .unwrap()
            .expect("the wake reverts");
        assert!(write.dormant, "the undo puts the item back to sleep");
        assert_eq!(
            write.dormant_since,
            Some(ts("2026-12-08T11:30:00Z")),
            "the old image gives its updated_at"
        );
        assert_eq!(
            write.updated_at,
            ts("2026-12-08T13:00:00Z"),
            "the undo time rides"
        );
    }
}
