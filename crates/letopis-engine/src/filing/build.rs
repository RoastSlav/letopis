//! The translation's working state: the operations built so far, and the resolution of
//! names to references (rule R12: the model only ever sees numbers).

use super::Known;
use super::known::{PersonMatch, ambiguous_line};
use letopis_core::aliases::fold;
use letopis_core::capture::CaptureSource;
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, ItemRef};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};
use std::collections::HashMap;

/// Accumulates operations while translating, so refs to new items can point back to the
/// `Create` that makes them (R12: the model only ever sees numbers).
pub(super) struct Builder {
    /// The operations so far, in order.
    pub(super) ops: Vec<ChangeOp>,
    /// (kind, folded name) → the ref of the item this filing creates for it, so a
    /// person and a project with the same name stay apart, and "Ivan" and "Иван" are
    /// the same new person.
    refs: HashMap<(ItemKind, String), ItemRef>,
    /// Created items as (kind, title), for the summary.
    pub(super) created: Vec<(ItemKind, String)>,
    /// People the message mentioned, in order, without duplicates.
    pub(super) people: Vec<String>,
    /// What the filing dropped, in words, for the summary.
    pub(super) warnings: Vec<String>,
    /// The items this filing has already changed: an `updates` entry and
    /// a verdict on the same item, or two verdicts on one number, keep the first — the
    /// second is dropped and logged, never a receipt line.
    pub(super) touched: std::collections::BTreeSet<ItemId>,
    /// New items that are the same thing as a live numbered item, deferred: their
    /// position in `json.items` and the stored item's id. Resolved after the `updates`
    /// and verdict steps (`dedupe::resolve`), when "already changed" is known
    ///
    pub(super) duplicates: Vec<(usize, ItemId)>,
    sensitivity: Sensitivity,
    /// Titles of stored items this filing raised to `Sensitive`, for the receipt.
    pub(super) raised: Vec<String>,
    /// The capture is an assistant app's own note: whatever it files is `Inferred`, and
    /// nothing it says upgrades an `Inferred` item to `Extracted`.
    pub(super) assistant_note: bool,
}

impl Builder {
    /// A builder for a filing at the capture's sensitivity and source.
    pub(super) fn new(sensitivity: Sensitivity, source: CaptureSource) -> Self {
        Self {
            ops: Vec::new(),
            refs: HashMap::new(),
            created: Vec::new(),
            people: Vec::new(),
            warnings: Vec::new(),
            touched: std::collections::BTreeSet::new(),
            duplicates: Vec::new(),
            sensitivity,
            raised: Vec::new(),
            assistant_note: source == CaptureSource::ApiNote,
        }
    }

    /// Remembers a person's name for the summary.
    pub(super) fn note_person(&mut self, name: &str) {
        if !self.people.iter().any(|p| p == name) {
            self.people.push(name.to_string());
        }
    }

    /// Pushes an operation and returns its index in `ops`.
    pub(super) fn push(&mut self, op: ChangeOp) -> usize {
        self.ops.push(op);
        self.ops.len() - 1
    }

    /// Pushes a warning unless the very same line is already there: one receipt line
    /// per ambiguous name per message, no repeats.
    pub(super) fn warn_once(&mut self, warning: String) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    /// A draft for a new item: extracted (inferred for an assistant's note), said, at the
    /// capture's sensitivity.
    pub(super) fn draft_for(&self, kind: ItemKind, name: &str) -> ItemDraft {
        let mut draft = ItemDraft::new(kind, name);
        draft.provenance = if self.assistant_note {
            Provenance::Inferred
        } else {
            Provenance::Extracted
        };
        draft.origin = Origin::Said;
        draft.sensitivity = self.sensitivity;
        draft
    }

    /// Raises a new draft when the model flagged it sensitive; the capture's own level
    /// already stands on it ([`draft_for`](Self::draft_for)). The model can only raise,
    /// never lower.
    pub(super) fn mark_draft(&self, draft: &mut ItemDraft, flag: bool) {
        if let Some(level) = self.sensitivity_for(flag) {
            draft.sensitivity = draft.sensitivity.stricter(level);
        }
    }

    /// The level a model flag asks for: `Sensitive` when set, nothing otherwise. One
    /// place, so every site reads the flag the same way.
    pub(super) fn sensitivity_for(&self, flag: bool) -> Option<Sensitivity> {
        flag.then_some(Sensitivity::Sensitive)
    }

    /// Whether an update to a stored item should raise it: the model flagged it, or the
    /// capture itself is `Sensitive` and the update really changes the item (`changes`).
    pub(super) fn wants_raise(&self, flag: bool, changes: bool) -> bool {
        flag || (changes && self.sensitivity == Sensitivity::Sensitive)
    }

    /// Makes `patch` raise the stored item `stored` when the model flagged the words
    /// about it, or when a `Sensitive` capture changes it (the item then holds at least
    /// the capture's level). `changes` says whether this reply really changes the item —
    /// a `waits_for` link counts, an empty patch alone does not.
    /// An item that is already `Sensitive` is left alone (no lowering, no empty write).
    /// Only a model flag puts the item in the receipt's lock list.
    pub(super) fn raise_stored(
        &mut self,
        patch: &mut ItemPatch,
        stored: &Item,
        flag: bool,
        changes: bool,
    ) {
        if stored.sensitivity != Sensitivity::Sensitive && self.wants_raise(flag, changes) {
            patch.sensitivity = Some(Sensitivity::Sensitive);
            if flag {
                self.note_raised(&stored.title);
            }
        }
    }

    /// Raises a stored item this filing already changed (an `updates` entry or an earlier
    /// verdict got there first, so a new change is dropped but its flag must not be): the
    /// sensitivity is merged into that item's update, or a sensitivity-only update is
    /// added. The title joins the receipt's updated list when it is not there yet.
    /// `changes` says whether the dropped verdict's update really changes the item: a
    /// `repeats` verdict on a `Sensitive` capture raises only when it does (or the model
    /// flagged it), so a repeat that carries no new link raises nothing.
    pub(super) fn raise_touched(
        &mut self,
        stored: &Item,
        flag: bool,
        changes: bool,
        updated: &mut Vec<String>,
    ) {
        if stored.sensitivity == Sensitivity::Sensitive || !self.wants_raise(flag, changes) {
            return;
        }
        let existing = self.ops.iter_mut().rev().find_map(|op| match op {
            ChangeOp::Update { id, patch, .. } if *id == stored.id => Some(patch),
            _ => None,
        });
        match existing {
            Some(patch) => patch.sensitivity = Some(Sensitivity::Sensitive),
            None => {
                self.push(ChangeOp::Update {
                    id: stored.id,
                    patch: ItemPatch {
                        sensitivity: Some(Sensitivity::Sensitive),
                        ..ItemPatch::default()
                    },
                    reason: "the message makes what it says about this sensitive".to_string(),
                });
            }
        }
        if flag {
            self.note_raised(&stored.title);
        }
        if !updated.contains(&stored.title) {
            updated.push(stored.title.clone());
        }
    }

    /// After a verdict's ops (from `first_op` on) are built: marks the user's words on
    /// the item's updates and raises it when the verdict was flagged, or — a `repeats`
    /// verdict only — when its update really changes the item: one that **sets** a url
    /// different from the item's. An absent patch url is no change — a repeat without a
    /// new link raises nothing, an item with a stored url included. Judged
    /// before `owner_words` runs: the provenance mark is not a content change. A flagged
    /// verdict whose text changed nothing still raises the item, in an update that
    /// carries only the sensitivity.
    pub(super) fn settle_reached(
        &mut self,
        item: &Item,
        first_op: usize,
        flag: bool,
        repeats: bool,
        related: bool,
        updated: &mut Vec<String>,
    ) {
        let changes = !repeats
            || self.ops[first_op..].iter().any(|op| match op {
                ChangeOp::Update { id, patch, .. } => {
                    *id == item.id
                        && matches!(&patch.url, Some(url) if url.as_deref() != item.url.as_deref())
                }
                _ => false,
            });
        let assistant_note = self.assistant_note;
        let want = item.sensitivity != Sensitivity::Sensitive && self.wants_raise(flag, changes);
        let mut reached = false;
        for op in &mut self.ops[first_op..] {
            if let ChangeOp::Update { id, patch, .. } = op
                && *id == item.id
            {
                owner_words(item, patch, assistant_note);
                if want {
                    patch.sensitivity = Some(Sensitivity::Sensitive);
                }
                reached = true;
            }
        }
        if reached && want && flag {
            self.note_raised(&item.title);
        }
        if !reached && related {
            let mut patch = ItemPatch::default();
            self.raise_stored(&mut patch, item, flag, false);
            if !patch.is_empty() {
                self.push(ChangeOp::Update {
                    id: item.id,
                    patch,
                    reason: "the message makes what it says about this sensitive".to_string(),
                });
                updated.push(item.title.clone());
            }
        }
    }

    /// Remembers that this filing raised the stored item titled `title`, for the receipt.
    pub(super) fn note_raised(&mut self, title: &str) {
        if !self.raised.iter().any(|t| t == title) {
            self.raised.push(title.to_string());
        }
    }

    /// Raises the item this filing creates at `r` when the model flagged it (a person
    /// or project made through a ref and flagged later in the reply).
    pub(super) fn raise_new(&mut self, r: ItemRef, flag: bool) {
        let level = self.sensitivity_for(flag);
        if let ItemRef::New(index) = r
            && let Some(level) = level
            && let Some(ChangeOp::Create { draft, .. }) = self.ops.get_mut(index)
        {
            draft.sensitivity = draft.sensitivity.stricter(level);
        }
    }

    /// A new Person or Project item named `name` with `body` and `aliases`, or the ref
    /// of one this filing already created for that name. The key is the **fold**, not
    /// the ASCII lowercase: "Ivan" and "Иван" in one message are one new
    /// person.
    pub(super) fn create_or_ref(
        &mut self,
        kind: ItemKind,
        name: &str,
        body: String,
        reason: &str,
        aliases: &[String],
    ) -> ItemRef {
        let key = (kind, fold(name));
        if let Some(r) = self.refs.get(&key) {
            return *r;
        }
        let mut draft = self.draft_for(kind, name);
        draft.body = body;
        draft.aliases = aliases.to_vec();
        let index = self.push(ChangeOp::Create {
            draft,
            reason: reason.to_string(),
        });
        let r = ItemRef::New(index);
        self.refs.insert(key, r);
        self.created.push((kind, name.to_string()));
        r
    }

    /// The ref of the Thing this filing already created for `name` — the same folded
    /// title, as [`create_or_ref`](Self::create_or_ref) keys it. `Some` when an
    /// `acquired` verdict should reuse that Thing instead of filing a second one for
    /// the same object.
    pub(super) fn thing_ref(&self, name: &str) -> Option<ItemRef> {
        self.refs.get(&(ItemKind::Thing, fold(name))).copied()
    }

    /// Remembers the ref of a Thing this filing created for `name`, so a later
    /// `acquired` verdict reuses it instead of filing a second Thing.
    pub(super) fn note_thing(&mut self, name: &str, r: ItemRef) {
        self.refs.insert((ItemKind::Thing, fold(name)), r);
    }

    /// Resolves a person or project name to a reference, creating the item when the store
    /// does not know it. `None` when the name is empty or missing — and for a person name
    /// that is **ambiguous**: the item keeps its fact, the person link stays
    /// empty, and the receipt names the candidates so the user can say which one.
    pub(super) fn resolve(
        &mut self,
        name: Option<&str>,
        known: &Known,
        kind: ItemKind,
    ) -> Option<ItemRef> {
        let name = name.map(str::trim).filter(|n| !n.is_empty())?;
        if kind == ItemKind::Person {
            self.note_person(name);
            return match known.person(name) {
                PersonMatch::One(item) => Some(ItemRef::Existing(item.id)),
                PersonMatch::Ambiguous(candidates) => {
                    self.warn_once(ambiguous_line(name, &candidates));
                    None
                }
                PersonMatch::None => {
                    let reason = format!("a new {} from the message", kind.as_str());
                    Some(self.create_or_ref(kind, name, String::new(), &reason, &[]))
                }
            };
        }
        if let Some(project) = known.project(name) {
            return Some(ItemRef::Existing(project.id));
        }
        let reason = format!("a new {} from the message", kind.as_str());
        Some(self.create_or_ref(kind, name, String::new(), &reason, &[]))
    }
}

/// The user's message touches an `Inferred` item: it now says so, so the patch sets
/// `Extracted`. Any other provenance is left alone; nothing here ever makes an item
/// `Inferred` after it exists. An assistant's note (`assistant_note`) is not the user's
/// message: it never upgrades anything.
pub(super) fn owner_words(
    item: &letopis_core::item::Item,
    patch: &mut letopis_core::change::ItemPatch,
    assistant_note: bool,
) {
    if !assistant_note && item.provenance == Provenance::Inferred {
        patch.provenance = Some(Provenance::Extracted);
    }
}
