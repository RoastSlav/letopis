//! The undo state: one change's record — the section's
//! keys before and after, the steps that put it back — the guard that reads it
//! and the redo steps of an undo of an undo. [`super::Settings`] holds the
//! records; this module owns the types and the record-side methods.

use std::str::FromStr;

use jiff::Timestamp;
use letopis_core::admin::{ChangeKind, DiffLine, KeyView};
use letopis_core::ids::ChangeId;

use super::Settings;
use super::keys::guard_trust;

/// One step an undo takes: put one settings key back as it was (`old: None`
/// when it did not exist before), or flip one plugin's `enabled` back.
#[derive(Clone)]
pub enum UndoStep {
    /// One settings key, back to `old` (removed when it did not exist).
    Key {
        /// The key's dotted path.
        path: String,
        /// The key as it was before the change; `None` when it did not exist.
        old: Option<KeyView>,
    },
    /// One plugin's `enabled` flag, back to `old`.
    PluginEnabled {
        /// The plugin's name.
        name: String,
        /// The flag as it was before the change.
        old: bool,
    },
}

/// A plugin change's `enabled` flag both sides of the change: the undo guard and the restore read this, the way the real undo
/// reads the stored section's `plugins.<name>.enabled` leaf.
#[derive(Clone)]
pub struct PluginFlag {
    /// The plugin's name.
    pub name: String,
    /// The flag as it stood before the change.
    pub before: bool,
    /// The flag as the change left it.
    pub after: bool,
}

/// One change's undo record: the section's keys as they
/// stood before and after the change — the real undo refuses when the current
/// section is not the change's "after" — the steps that put the section back,
/// and a plugin change's flag for the same check.
#[derive(Clone)]
pub struct Record {
    /// The section the change touched.
    pub section: String,
    /// The section's keys before the change; `None` when it stood nowhere.
    pub before: Option<Vec<KeyView>>,
    /// The section's keys as the change left them.
    pub after: Vec<KeyView>,
    /// The steps that put the section back to `before`.
    pub steps: Vec<UndoStep>,
    /// A plugin change's enabled flag, when the change is one.
    pub plugin: Option<PluginFlag>,
}

impl Settings {
    /// One change's undo record: `None` when the change has none (a logged
    /// change that cannot be undone). The record stands: an undo row can
    /// itself be undone.
    pub fn record(&self, change: ChangeId) -> Option<Record> {
        self.records.lock().unwrap().get(&change).cloned()
    }

    /// Store one change's undo record.
    pub(super) fn remember(&self, id: ChangeId, record: Record) {
        self.records.lock().unwrap().insert(id, record);
    }

    /// One section's keys as they stand now, empty when the section stands
    /// nowhere — the undo guard's "current section" side.
    pub fn section_keys(&self, section: &str) -> Vec<KeyView> {
        self.sections
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.name == section)
            .map_or_else(Vec::new, |entry| entry.keys.clone())
    }

    /// The steps that put a section back the way the change had left it: the
    /// undo of an undo. A plugin change flips the flag
    /// back; a settings change stands every key of the change's "after".
    pub fn redo_steps(&self, record: &Record) -> Vec<UndoStep> {
        let mut steps: Vec<UndoStep> = Vec::new();
        if let Some(flag) = &record.plugin {
            steps.push(UndoStep::PluginEnabled {
                name: flag.name.clone(),
                old: flag.after,
            });
            return steps;
        }
        for key in &record.after {
            steps.push(UndoStep::Key {
                path: key.path.clone(),
                old: Some(key.clone()),
            });
        }
        if let Some(before) = &record.before {
            for key in before {
                if !record.after.iter().any(|other| other.path == key.path) {
                    steps.push(UndoStep::Key {
                        path: key.path.clone(),
                        old: None,
                    });
                }
            }
        }
        steps
    }

    /// The real undo's trust guard (b): the restore must
    /// not newly trust a provider — undoing an untrust and redoing an undone
    /// trust both refuse, as the real `guard_trust` over the restored section.
    pub fn guard_restore(&self, record: &Record) -> Option<String> {
        if record.plugin.is_some() {
            return None;
        }
        let current = self.section_keys(&record.section);
        let mut after = current.clone();
        for step in &record.steps {
            if let UndoStep::Key { path, old } = step {
                match old {
                    Some(key) => match after.iter().position(|other| other.path == *path) {
                        Some(at) => after[at] = key.clone(),
                        None => after.push(key.clone()),
                    },
                    None => after.retain(|other| other.path != *path),
                }
            }
        }
        guard_trust(&current, &after, &self.start)
    }

    /// The undo of one change: an `UndoOf` row over the restored keys' lines,
    /// and its own record so the undo itself can be undone. Returns the undo row's id.
    pub fn log_undo(
        &self,
        undone: ChangeId,
        record: &Record,
        redo: Vec<UndoStep>,
        lines: Vec<DiffLine>,
        now: Timestamp,
    ) -> ChangeId {
        let row = self
            .history
            .lock()
            .unwrap()
            .iter()
            .find(|row| ChangeId::from_str(&row.id).is_ok_and(|id| id == undone))
            .cloned();
        let (short, section) = row.map_or_else(
            || (String::new(), record.section.clone()),
            |row| (row.short_id, row.section),
        );
        let id = self.log(&section, ChangeKind::UndoOf { short_id: short }, lines, now);
        let plugin = record.plugin.as_ref().map(|flag| PluginFlag {
            name: flag.name.clone(),
            before: flag.after,
            after: flag.before,
        });
        self.remember(
            id,
            Record {
                section: section.clone(),
                before: Some(record.after.clone()),
                after: record.before.clone().unwrap_or_default(),
                steps: redo,
                plugin,
            },
        );
        id
    }
}
