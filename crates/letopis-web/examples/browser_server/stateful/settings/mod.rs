//! The settings side of the stateful admin port: the sections,
//! their history and diffs, the pending count and the undo snapshots. Every
//! write changes what the reads return — a saved value stands on the reloaded
//! page, an undo restores the old one — the way the real hub's port would. A
//! collector write (the page's inline TOML table at `collector.<client>`) is
//! spread into the `collector.<client>.<member>.<field>` keys the collector
//! page reads back.

use std::collections::BTreeMap;
use std::sync::Mutex;

use jiff::Timestamp;
use letopis_core::admin::{
    AdminReply, BootstrapKind, ChangeKind, DiffLine, KeyLayer, KeyView, SectionSource, SectionView,
    SettingsChangeDiff, SettingsChangeView, SettingsDone,
};
use letopis_core::ids::ChangeId;
use letopis_core::ports::AdminError;

mod history;
mod keys;
mod undo;
use keys::{
    client_of, collector_table_path, expand_collector, guard_trust, key_text, leaves, parse_raw,
    remove_key, remove_prefix, section_of, short_of, write_key,
};
pub use undo::{PluginFlag, Record, UndoStep};

/// The settings state: sections, history, diffs, undo snapshots, pending.
pub struct Settings {
    sections: Mutex<Vec<SectionView>>,
    /// Newest first, as the page lists them.
    history: Mutex<Vec<SettingsChangeView>>,
    /// Newest first, in the same order as the history.
    diffs: Mutex<Vec<SettingsChangeDiff>>,
    /// One change's undo record, by its id; only the writes that can be undone.
    records: Mutex<BTreeMap<ChangeId, Record>>,
    /// The sections' leaves as the running hub started with (and as the last
    /// apply left them): the pending count is the leaves that differ from this
    /// snapshot, the collector excluded — the real `pending_count` over the
    /// stored sections.
    base: Mutex<BTreeMap<String, String>>,
    /// The `/__pending/{n}` route's forced answer, when it set one; an `Err`
    /// fails the read like the fake's `set_pending` does (the 999 case).
    forced: Mutex<Option<Result<usize, AdminError>>>,
    /// The providers' trusted flags as the running hub started with
    /// (a): the trust guard's before side, where a provider holds no
    /// written key — the real guard's config file under the stored overlay.
    start: Vec<(String, bool)>,
}

impl Settings {
    /// New over the fake's canned sections, history and diffs: the start
    /// snapshot is what the sections hold now. Every
    /// section's keys are sorted here: the records and
    /// the restore all keep one order, so a seed in another order cannot make
    /// the undo guard read a section as changed. `start` carries the providers'
    /// trusted flags as the running hub began with (a).
    pub fn new(
        mut sections: Vec<SectionView>,
        history: Vec<SettingsChangeView>,
        diffs: Vec<SettingsChangeDiff>,
        start: Vec<(String, bool)>,
    ) -> Settings {
        for section in &mut sections {
            section
                .keys
                .sort_by(|left, right| left.path.cmp(&right.path));
        }
        let base = leaves(&sections);
        Settings {
            sections: Mutex::new(sections),
            history: Mutex::new(history),
            diffs: Mutex::new(diffs),
            records: Mutex::new(BTreeMap::new()),
            base: Mutex::new(base),
            forced: Mutex::new(None),
            start,
        }
    }

    /// Every section, as it stands after the writes.
    pub fn sections(&self) -> Vec<SectionView> {
        self.sections.lock().unwrap().clone()
    }

    /// The history, newest first, at most `limit` rows.
    pub fn history(&self, limit: u32) -> Vec<SettingsChangeView> {
        self.history
            .lock()
            .unwrap()
            .iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .cloned()
            .collect()
    }

    /// The diffs, newest first, at most `limit` entries.
    pub fn diffs(&self, limit: u32) -> Vec<SettingsChangeDiff> {
        self.diffs
            .lock()
            .unwrap()
            .iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .cloned()
            .collect()
    }

    /// How many changes wait for a restart: the leaves
    /// of the sections that differ from the start/apply snapshot, the
    /// collector's keys excluded — set plus undo is zero, a same-value save is
    /// zero, a collector save is zero. The `/__pending/{n}` route's forced
    /// answer stands over the count when it set one, until the apply clears it.
    pub fn pending(&self) -> Result<usize, AdminError> {
        if let Some(forced) = self.forced.lock().unwrap().clone() {
            return forced;
        }
        let base = self.base.lock().unwrap().clone();
        let now = leaves(&self.sections.lock().unwrap());
        let changed = now
            .iter()
            .filter(|(path, text)| {
                base.get(path.as_str())
                    .is_none_or(|old| old.as_str() != text.as_str())
            })
            .count();
        let gone = base
            .iter()
            .filter(|(path, _)| !now.contains_key(path.as_str()))
            .count();
        Ok(changed + gone)
    }

    /// Set the pending count the `/__pending/{n}` route drives.
    pub fn set_pending(&self, result: Result<usize, AdminError>) {
        *self.forced.lock().unwrap() = Some(result);
    }

    /// Apply the settings: the snapshot becomes what the sections hold, so
    /// nothing waits for a restart any more — and the
    /// `/__pending/{n}` route's forced count ends with it (c): the
    /// restart leaves nothing waiting, so the forced answer goes too and the
    /// leaves read again.
    pub fn apply(&self) -> AdminReply<String> {
        let sections = self.sections.lock().unwrap().clone();
        *self.base.lock().unwrap() = leaves(&sections);
        *self.forced.lock().unwrap() = None;
        AdminReply::Done("restart requested".into())
    }

    /// The index of the section, creating it when it stands nowhere: the real `set` writes a section that was not stored
    /// yet — the first collector save on an empty server — as a saved one.
    fn section_index(sections: &mut Vec<SectionView>, section: &str) -> usize {
        if let Some(index) = sections.iter().position(|entry| entry.name == section) {
            return index;
        }
        sections.push(SectionView {
            name: section.into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: Vec::new(),
        });
        sections.len() - 1
    }

    /// Write one settings value: the key changes in its section, the history,
    /// the diff and the pending count move, and the undo steps remember the
    /// old key. A collector path (`collector.<client>`) takes the page's
    /// inline TOML table and spreads it into the client's keys.
    pub fn set(
        &self,
        path: &str,
        raw: &str,
        now: Timestamp,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        let mut sections = self.sections.lock().unwrap();
        let section = section_of(path);
        let index = Self::section_index(&mut sections, &section);
        let before_keys = sections[index].keys.clone();
        let mut candidate = sections[index].clone();
        let mut steps: Vec<UndoStep> = Vec::new();
        let mut lines: Vec<DiffLine> = Vec::new();
        let outcome = if collector_table_path(path) {
            expand_collector(&mut candidate, client_of(path), raw, &mut steps, &mut lines)
        } else {
            write_key(&mut candidate, path, parse_raw(raw), &mut steps, &mut lines)
        };
        if let Err(text) = outcome {
            return Ok(AdminReply::Refused(text));
        }
        candidate
            .keys
            .sort_by(|left, right| left.path.cmp(&right.path));
        // The real guard_trust (b): a write that would
        // newly trust a provider refuses before anything is written.
        if let Some(text) = guard_trust(&before_keys, &candidate.keys, &self.start) {
            return Ok(AdminReply::Refused(text));
        }
        let after_keys = candidate.keys.clone();
        sections[index] = candidate;
        drop(sections);
        let id = self.log(&section, ChangeKind::Set, lines, now);
        self.remember(
            id,
            Record {
                section: section.clone(),
                before: Some(before_keys),
                after: after_keys,
                steps,
                plugin: None,
            },
        );
        Ok(AdminReply::Done(SettingsDone {
            text: format!("Saved {path}{}", tail(&section)),
            change: Some(id.0),
        }))
    }

    /// Remove one stored settings value: the key leaves its section (a
    /// collector path removes the whole client), the log and the pending count
    /// move, and the undo steps remember the old keys. A key that was not
    /// stored answers `Done` with no change row, and so does a section that
    /// stands nowhere (b).
    pub fn unset(
        &self,
        path: &str,
        now: Timestamp,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        let mut sections = self.sections.lock().unwrap();
        let section = section_of(path);
        // A section that stands nowhere holds no key either (b): the
        // real unset takes the section out of the stored map, finds nothing in
        // it and answers the not-stored words — Done, no change row.
        let Some(index) = sections.iter().position(|entry| entry.name == section) else {
            return Ok(AdminReply::Done(SettingsDone {
                text: format!("{path} is not stored; nothing to unset"),
                change: None,
            }));
        };
        let before_keys = sections[index].keys.clone();
        let mut steps: Vec<UndoStep> = Vec::new();
        let mut lines: Vec<DiffLine> = Vec::new();
        let removed = if collector_table_path(path) {
            remove_prefix(
                &mut sections[index],
                client_of(path),
                &mut steps,
                &mut lines,
            )
        } else if sections[index]
            .keys
            .iter()
            .any(|key| key.path == path && key.layer != KeyLayer::Db)
        {
            // The real unset answers the file's copy:
            // a key the server does not store stands "only in the file", and
            // writes nothing.
            return Ok(AdminReply::Done(SettingsDone {
                text: format!("{path} is only in the file; nothing to unset"),
                change: None,
            }));
        } else {
            remove_key(&mut sections[index], path, &mut steps, &mut lines)
        };
        if !removed {
            return Ok(AdminReply::Done(SettingsDone {
                text: format!("{path} is not stored; nothing to unset"),
                change: None,
            }));
        }
        sections[index]
            .keys
            .sort_by(|left, right| left.path.cmp(&right.path));
        let after_keys = sections[index].keys.clone();
        drop(sections);
        let id = self.log(&section, ChangeKind::Unset, lines, now);
        self.remember(
            id,
            Record {
                section: section.clone(),
                before: Some(before_keys),
                after: after_keys,
                steps,
                plugin: None,
            },
        );
        Ok(AdminReply::Done(SettingsDone {
            text: format!("Removed the saved value of {path}{}", tail(&section)),
            change: Some(id.0),
        }))
    }

    /// The written trust flag of one provider: `Some` when the `providers`
    /// section holds `providers.<name>.trusted`, `None` when nothing was
    /// written for it — the effective trust the real `trust` reads (the stored
    /// overlay over the running config).
    pub fn trusted_value(&self, name: &str) -> Option<bool> {
        let prefix = format!("providers.{}.trusted", name);
        self.sections
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.name == "providers")
            .and_then(|section| {
                section
                    .keys
                    .iter()
                    .find(|key| key.path == prefix)
                    .map(|key| key.value == "true")
            })
    }

    /// A trust write: `providers.<name>.trusted` set
    /// to `trusted`, logged with the real trust's words — the provider's name over
    /// the restart sentence, no change id — undoable and pending like every
    /// settings write. The trusted flag the providers list shows flips only at
    /// the apply.
    pub fn set_trust(
        &self,
        name: &str,
        trusted: bool,
        now: Timestamp,
    ) -> Result<AdminReply<String>, AdminError> {
        let path = format!("providers.{name}.trusted");
        let raw = trusted.to_string();
        let mut sections = self.sections.lock().unwrap();
        let section = section_of(&path);
        let index = Self::section_index(&mut sections, &section);
        let before_keys = sections[index].keys.clone();
        let mut steps: Vec<UndoStep> = Vec::new();
        let mut lines: Vec<DiffLine> = Vec::new();
        if let Err(text) = write_key(
            &mut sections[index],
            &path,
            parse_raw(&raw),
            &mut steps,
            &mut lines,
        ) {
            return Ok(AdminReply::Refused(text));
        }
        sections[index]
            .keys
            .sort_by(|left, right| left.path.cmp(&right.path));
        let after_keys = sections[index].keys.clone();
        drop(sections);
        let id = self.log(&section, ChangeKind::Set, lines, now);
        self.remember(
            id,
            Record {
                section: section.clone(),
                before: Some(before_keys),
                after: after_keys,
                steps,
                plugin: None,
            },
        );
        let words = if trusted {
            "now trusted"
        } else {
            "no longer trusted"
        };
        Ok(AdminReply::Done(format!(
            "{name} is {words}{}",
            tail(&section)
        )))
    }

    /// One key back as it was; the diff lines the restore made.
    pub fn restore_key(&self, path: &str, old: Option<KeyView>) -> Vec<DiffLine> {
        let mut sections = self.sections.lock().unwrap();
        let section = section_of(path);
        let Some(index) = sections.iter().position(|entry| entry.name == section) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        match old {
            Some(previous) => {
                let position = sections[index].keys.iter().position(|key| key.path == path);
                match position {
                    Some(at) => {
                        // A Changed line stands only when the value differs: the real diff shows no line
                        // for equal leaves.
                        let from = key_text(&sections[index].keys[at]);
                        let to = key_text(&previous);
                        if from != to {
                            lines.push(DiffLine::Changed {
                                path: path.into(),
                                from,
                                to,
                            });
                        }
                        sections[index].keys[at] = previous;
                    }
                    None => {
                        lines.push(DiffLine::Added {
                            path: path.into(),
                            value: key_text(&previous),
                        });
                        sections[index].keys.push(previous);
                    }
                }
            }
            None => {
                if let Some(at) = sections[index].keys.iter().position(|key| key.path == path) {
                    let previous = sections[index].keys.remove(at);
                    lines.push(DiffLine::Removed {
                        path: path.into(),
                        value: key_text(&previous),
                    });
                }
            }
        }
        sections[index]
            .keys
            .sort_by(|left, right| left.path.cmp(&right.path));
        lines
    }

    /// A plugin's `enabled` write: the logged, undoable change row,
    /// its diff over the `plugins.<name>.enabled` leaf, its undo step and its
    /// record — the flag both sides of the change.
    pub fn log_plugin_enabled(
        &self,
        name: &str,
        old: bool,
        enabled: bool,
        now: Timestamp,
    ) -> SettingsDone {
        let path = format!("plugins.{name}.enabled");
        let lines = vec![DiffLine::Changed {
            path: path.clone(),
            from: old.to_string(),
            to: enabled.to_string(),
        }];
        let steps = vec![UndoStep::PluginEnabled {
            name: name.into(),
            old,
        }];
        let id = self.log("plugins", ChangeKind::Set, lines, now);
        self.remember(
            id,
            Record {
                section: "plugins".into(),
                before: None,
                after: Vec::new(),
                steps,
                plugin: Some(PluginFlag {
                    name: name.into(),
                    before: old,
                    after: enabled,
                }),
            },
        );
        SettingsDone {
            text: format!("Saved plugins.{name}.enabled{}", tail("plugins")),
            change: Some(id.0),
        }
    }

    /// Log one change: the history row and the diff; the caller builds the
    /// reply's text and remembers the undo record. Returns the change's id.
    fn log(
        &self,
        section: &str,
        kind: ChangeKind,
        lines: Vec<DiffLine>,
        now: Timestamp,
    ) -> ChangeId {
        let id = ChangeId::new();
        let full = id.to_string();
        let row = SettingsChangeView {
            id: full.clone(),
            short_id: short_of(&full),
            at: now,
            by: "web".into(),
            section: section.into(),
            kind,
        };
        self.history.lock().unwrap().insert(0, row);
        self.diffs
            .lock()
            .unwrap()
            .insert(0, SettingsChangeDiff { id: full, lines });
        id
    }
}

/// The tail a change's words end with ('s rule, as the
/// real `apply_tail` words it): the collector waits for its next run, every
/// other section for the restart.
pub fn tail(section: &str) -> &'static str {
    if section == "collector" {
        ". The collector picks this up on its next run."
    } else {
        ". It takes effect after a restart."
    }
}
