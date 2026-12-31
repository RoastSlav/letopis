//! Change sets: the only way knowledge changes.
//!
//! A step (filing, the check, tidy…) produces a [`ChangeSet`]. The store applies it atomically
//! and records every operation in the change log with a before-image, so it can be shown as a
//! receipt and undone.

use crate::collection::MAX_NAME_CHARS;
use crate::error::DomainError;
use crate::ids::{CaptureId, ChangeId, CollectionId, ItemId, PageId, RunId};
use crate::pages::validate_content;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

mod apply;
mod draft;
mod evidence;
mod op;
mod patch_wire;
pub mod revert;

pub use apply::{
    apply_patch, merged_topics, refuse_confirmed, resolve, resolve_opt, resolve_opt_id,
    resolve_patch, resolved_id, stamp_dormant_since,
};
pub use draft::{ImportInfo, ItemDraft, ItemPatch};
pub use evidence::{
    LeftoverEvidence, evidence_pairs, evidence_standing, in_effect, latest_adding_run,
};
pub use op::ChangeOp;

/// Which step produced a change set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// The quick pass filing a capture.
    Filing,
    /// The check step fixing a filing.
    Check,
    /// The tidy pass.
    Tidy,
    /// A word fix from the vocabulary.
    WordFix,
    /// The user's own action (a button, a command).
    User,
    /// The answer step's own work while answering a question:
    /// price prefetches and the like — the engine's runs, not the user's.
    Answer,
    /// An import.
    Import,
    /// Undoing an earlier run.
    Undo,
    /// A standing page change: a page created, refreshed, archived or undone.
    /// Pages are derived views, not knowledge — the run changes no item — but it is
    /// logged and undoable like any other change.
    Page,
}

impl RunKind {
    /// The name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Filing => "filing",
            Self::Check => "check",
            Self::Tidy => "tidy",
            Self::WordFix => "word_fix",
            Self::User => "user",
            Self::Answer => "answer",
            Self::Import => "import",
            Self::Undo => "undo",
            Self::Page => "page",
        }
    }

    /// Every kind, in the order the pages list them. The kind filter and its
    /// links are built from this — one typed list, no typed-in names.
    pub const ALL: [RunKind; 9] = [
        Self::Filing,
        Self::Check,
        Self::Tidy,
        Self::WordFix,
        Self::User,
        Self::Answer,
        Self::Import,
        Self::Undo,
        Self::Page,
    ];

    /// The kind its database name spells ([`as_str`](Self::as_str)), `None`
    /// when no kind has that name.
    pub fn from_name(name: &str) -> Option<RunKind> {
        RunKind::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// Whether the kind is work Letopis does on its own for a capture: filing, the
    /// check, the answer step's own work, tidy and word fixes. Never the user, an
    /// import, an undo or a page — those are the user's or the system's own doing,
    /// not automatic runs of a message.
    #[must_use]
    pub const fn is_automatic(self) -> bool {
        matches!(
            self,
            Self::Filing | Self::Check | Self::Answer | Self::Tidy | Self::WordFix
        )
    }
}

/// The conflict a store answers when a `Check` or `Answer` set arrives for a capture
/// whose filing was undone: the check step answers it by setting the capture
/// `Checked` and sending nothing, and `store_prices` logs it and returns `Ok`.
pub const FILING_UNDONE_CONFLICT: &str = "the filing of this message was undone";

/// A reference to an item inside a change set: an existing one, or one created earlier in the
/// same set (by the index of its `Create` operation in `ops`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemRef {
    /// An item that already exists.
    Existing(ItemId),
    /// The item created by `ops[index]`, which must be a `Create` that comes earlier.
    New(usize),
}

/// A reference to a collection inside a change set: an existing one, or one created earlier in
/// the same set (by the index of its `CreateCollection` operation in `ops`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionRef {
    /// A collection that already exists.
    Existing(CollectionId),
    /// The collection created by `ops[index]`, which must be a `CreateCollection` that comes
    /// earlier.
    New(usize),
}

/// How two items relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// The source is about the target (a note about a person).
    About,
    /// The source is for the target (a gift idea for a person, a promise to someone).
    For,
    /// The source is part of the target.
    PartOf,
    /// Both are the same thing (kept after a merge).
    SameAs,
    /// The source replaces the target (a new decision replaces an old one).
    Replaces,
    /// The source waits for the target: "I'll finish the move of
    /// monitoring when I get the mini PC" — the source item waits for the target item
    /// to exist; closing the target meets the wait.
    WaitsFor,
}

/// One operation in a change set. Every operation carries a short reason in plain words; it is
/// shown in receipts and the change log.
/// A set of operations from one step, applied atomically.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeSet {
    /// Which step produced it.
    pub run: RunKind,
    /// The capture it came from, when there is one.
    pub capture: Option<CaptureId>,
    /// The operations, in order.
    pub ops: Vec<ChangeOp>,
    /// The model role that produced the set: the filing and check steps set
    /// it from the call that made the set, so the run row records which role filed
    /// the items and the quality metrics can group by it. `None` for every other
    /// run, and for sets stored before the field existed.
    #[serde(default)]
    pub role: Option<String>,
    /// The model id that produced the set, when the response named one.
    #[serde(default)]
    pub model: Option<String>,
}

impl ChangeSet {
    /// An empty set for a step.
    pub fn new(run: RunKind, capture: Option<CaptureId>) -> Self {
        Self {
            run,
            capture,
            ops: Vec::new(),
            role: None,
            model: None,
        }
    }

    /// Attributes the set to the model run that produced it: the role and the
    /// model id, recorded on the run row so the quality metrics can group the items
    /// by them.
    #[must_use]
    pub fn attributed(mut self, role: crate::model::Role, model: impl Into<String>) -> Self {
        self.role = Some(role.as_str().to_string());
        self.model = Some(model.into());
        self
    }

    /// Checks everything that can be checked without the store: drafts are valid, reasons are
    /// not empty, `ItemRef::New(i)` points to an earlier `Create`, `CollectionRef::New(i)`
    /// points to an earlier `CreateCollection`, collection names are not empty and not too
    /// long, updates are not empty, and import info only rides on import runs.
    pub fn validate(&self) -> Result<(), DomainError> {
        let check_ref = |r: &ItemRef, at: usize| -> Result<(), DomainError> {
            if let ItemRef::New(i) = *r {
                let ok = i < at && matches!(self.ops.get(i), Some(ChangeOp::Create { .. }));
                if !ok {
                    return Err(DomainError::invalid(
                        "item_ref",
                        format!("op {at} refers to op {i}, which is not an earlier create"),
                    ));
                }
            }
            Ok(())
        };
        let check_collection_ref = |r: &CollectionRef, at: usize| -> Result<(), DomainError> {
            if let CollectionRef::New(i) = *r {
                let ok =
                    i < at && matches!(self.ops.get(i), Some(ChangeOp::CreateCollection { .. }));
                if !ok {
                    return Err(DomainError::invalid(
                        "collection_ref",
                        format!(
                            "op {at} refers to op {i}, which is not an earlier collection create"
                        ),
                    ));
                }
            }
            Ok(())
        };
        for (at, op) in self.ops.iter().enumerate() {
            if op.reason().trim().is_empty() {
                return Err(DomainError::invalid(
                    "reason",
                    format!("op {at} has no reason"),
                ));
            }
            match op {
                ChangeOp::Create { draft, .. } => {
                    draft.validate()?;
                    if self.run != RunKind::Import && draft.import.is_some() {
                        return Err(DomainError::invalid(
                            "import",
                            format!(
                                "op {at} carries import times and captures; only an import run may"
                            ),
                        ));
                    }
                    for r in [&draft.project, &draft.person].into_iter().flatten() {
                        check_ref(r, at)?;
                    }
                }
                ChangeOp::Update { patch, .. } => {
                    if patch.is_empty() {
                        return Err(DomainError::invalid("patch", format!("op {at} is empty")));
                    }
                    // A repeat set by an update is checked
                    // here too — an every-0 count or a lead over the cap must
                    // not reach the store, which would refuse the whole set.
                    if let Some(Some(repeat)) = &patch.repeat {
                        repeat.validate()?;
                    }
                    for r in [&patch.project, &patch.person]
                        .into_iter()
                        .flatten()
                        .flatten()
                    {
                        check_ref(r, at)?;
                    }
                }
                ChangeOp::Link { from, to, .. } => {
                    check_ref(from, at)?;
                    check_ref(to, at)?;
                }
                ChangeOp::CreateCollection { name, .. } => {
                    if name.trim().is_empty() {
                        return Err(DomainError::invalid("name", format!("op {at} has no name")));
                    }
                    if name.trim().chars().count() > MAX_NAME_CHARS {
                        return Err(DomainError::invalid(
                            "name",
                            format!("op {at} has a name over {MAX_NAME_CHARS} characters"),
                        ));
                    }
                }
                ChangeOp::AddToCollection {
                    collection, item, ..
                } => {
                    check_collection_ref(collection, at)?;
                    check_ref(item, at)?;
                }
                ChangeOp::Remove { .. }
                | ChangeOp::MergeTopics { .. }
                | ChangeOp::RemoveFromCollection { .. } => {}
                ChangeOp::CreatePage {
                    question, scope, ..
                } => {
                    // A created page starts empty; the first refresh fills it.
                    scope.validate()?;
                    validate_content(question, &[])?;
                }
                ChangeOp::UpdatePage {
                    question, sections, ..
                } => {
                    // The question keeps its cap when the change replaces it; the
                    // sections hold every block cap (R13). A page may hold no sections
                    // at all — created empty, emptied by a retraction or a delta, or
                    // archived quiet — but a section it holds must have a block.
                    if let Some(question) = question {
                        validate_content(question, &[])?;
                    }
                    if sections.iter().any(|s| s.blocks.is_empty()) {
                        return Err(DomainError::invalid(
                            "sections",
                            format!("op {at} leaves a section empty; remove it or fill it"),
                        ));
                    }
                    validate_content("question", sections)?;
                }
                // The user marker: the ref follows the set's rules like
                // a link end — `New(i)` must point at an earlier create.
                ChangeOp::SetOwner { owner, .. } => check_ref(owner, at)?,
                // Only the user removes evidence: no model step can
                // emit the op, and the stores decide again inside the transaction.
                ChangeOp::DropEvidence { .. } if self.run != RunKind::User => {
                    return Err(DomainError::invalid(
                        "drop_evidence",
                        format!("op {at}: only the owner removes evidence"),
                    ));
                }
                ChangeOp::DropEvidence { .. } => {}
            }
        }
        Ok(())
    }
}

/// One change-log row written by applying a set. Most operations write one row; `MergeTopics`
/// writes one per item it retagged (none when no item had the topics). An operation that
/// changed nothing — a re-add of an item already in the collection — writes no row: `change`
/// is `None`, and undoing such a run can never remove an older membership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedChange {
    /// The change-log entry, `None` when the operation wrote no row.
    pub change: Option<ChangeId>,
    /// The index of the operation in the set.
    pub op_index: usize,
    /// The item it touched (for a `Link`, the source item).
    pub item: Option<ItemId>,
}

/// The result of applying a change set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedRun {
    /// The run's id (undo target).
    pub run: RunId,
    /// The change-log rows, in operation order.
    pub changes: Vec<AppliedChange>,
}

impl AppliedRun {
    /// The id of the item created by `ops[op_index]`, if that op was a create.
    pub fn created(&self, op_index: usize) -> Option<ItemId> {
        self.changes
            .iter()
            .find(|c| c.op_index == op_index)
            .and_then(|c| c.item)
    }
}

/// What to undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoTarget {
    /// One operation.
    Change(ChangeId),
    /// A whole run.
    Run(RunId),
    /// A filing and everything Letopis did for its message: the filing run
    /// and its capture's automatic follow-up runs, in one undo run.
    Filing(RunId),
}

/// One change-log entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeRecord {
    /// Its id.
    pub id: ChangeId,
    /// The run it belongs to.
    pub run: RunId,
    /// Which step.
    pub run_kind: RunKind,
    /// The capture behind the run.
    pub capture: Option<CaptureId>,
    /// The item it touched; `None` for a `CreateCollection`.
    pub item: Option<ItemId>,
    /// The collection it touched (`CreateCollection`, `AddToCollection`,
    /// `RemoveFromCollection`); `None` for everything else.
    pub collection: Option<CollectionId>,
    /// The page it touched (`CreatePage`, `UpdatePage`); `None` for everything
    /// else. Pages are derived views: the row changes no item, but it is logged and
    /// undone like any change.
    pub page: Option<PageId>,
    /// The operation, as applied.
    pub op: ChangeOp,
    /// The item as it was before (JSON of [`crate::item::Item`]); `None` for a create.
    /// For a page operation it is the JSON of the page's state before the operation.
    pub before: Option<serde_json::Value>,
    /// When it was applied.
    pub at: Timestamp,
    /// When it was undone, if it was. A change is in effect exactly when this is empty.
    pub undone_at: Option<Timestamp>,
    /// The row this row undid: a change row and the retraction rows an undo run
    /// makes itself leave it `None`; an undo row points at the change row it reverted; a
    /// redo row points at the undo row it redid. `None` on rows written before the column
    /// existed.
    pub undoes_change: Option<ChangeId>,
}

/// A run in short, for lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run.
    pub run: RunId,
    /// Which step.
    pub kind: RunKind,
    /// The capture behind it.
    pub capture: Option<CaptureId>,
    /// How many operations.
    pub changes: usize,
    /// When.
    pub at: Timestamp,
    /// Whether it was undone.
    pub undone: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{ItemKind, Sensitivity};

    /// Every kind round-trips through its name; the count is pinned so a new
    /// variant breaks this test on purpose until the pages list it too.
    #[test]
    fn from_name_round_trips_every_kind() {
        for kind in RunKind::ALL {
            assert_eq!(RunKind::from_name(kind.as_str()), Some(kind));
        }
        assert_eq!(RunKind::from_name("nope"), None);
        assert_eq!(RunKind::ALL.len(), 9);
    }

    #[test]
    fn new_refs_must_point_back_to_a_create() {
        let mut set = ChangeSet::new(RunKind::Filing, None);
        let mut task = ItemDraft::new(ItemKind::Task, "Fix the welder pump");
        task.project = Some(ItemRef::New(1));
        set.ops.push(ChangeOp::Create {
            draft: task,
            reason: "said".into(),
        });
        set.ops.push(ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Project, "The car"),
            reason: "said".into(),
        });
        assert!(set.validate().is_err());
        set.ops.swap(0, 1);
        if let ChangeOp::Create { draft, .. } = &mut set.ops[1] {
            draft.project = Some(ItemRef::New(0));
        }
        assert!(set.validate().is_ok());
    }

    #[test]
    fn empty_reason_and_patch_are_rejected() {
        let mut set = ChangeSet::new(RunKind::Tidy, None);
        set.ops.push(ChangeOp::Update {
            id: ItemId::new(),
            patch: ItemPatch::default(),
            reason: "x".into(),
        });
        assert!(set.validate().is_err());
        set.ops[0] = ChangeOp::Remove {
            id: ItemId::new(),
            reason: " ".into(),
        };
        assert!(set.validate().is_err());
    }

    #[test]
    fn only_import_runs_carry_import_info() {
        let info = ImportInfo {
            created_at: "2023-05-01T08:05:00Z".parse().unwrap(),
            updated_at: "2023-06-01T09:00:00Z".parse().unwrap(),
            capture: None,
        };
        let mut draft = ItemDraft::new(ItemKind::Note, "An old note");
        draft.import = Some(info);
        for run in [
            RunKind::Filing,
            RunKind::Check,
            RunKind::Tidy,
            RunKind::WordFix,
            RunKind::User,
            RunKind::Undo,
        ] {
            let set = ChangeSet {
                run,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: draft.clone(),
                    reason: "x".into(),
                }],
                role: None,
                model: None,
            };
            assert!(set.validate().is_err(), "{run:?} must be refused");
        }
        let set = ChangeSet {
            run: RunKind::Import,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "imported".into(),
            }],
            role: None,
            model: None,
        };
        assert!(set.validate().is_ok());
    }

    #[test]
    fn collection_refs_point_back_and_names_hold() {
        let mut set = ChangeSet::new(RunKind::Tidy, None);
        // A create before the add, and the add points at it: valid.
        set.ops.push(ChangeOp::CreateCollection {
            name: "Home lab".into(),
            sensitivity: Sensitivity::Normal,
            reason: "they belong together".into(),
        });
        set.ops.push(ChangeOp::AddToCollection {
            collection: CollectionRef::New(0),
            item: ItemRef::New(0),
            sensitivity: Sensitivity::Normal,
            reason: "the same night's filing".into(),
        });
        // Op 1's item ref points at a CreateCollection, not a Create: refused.
        assert!(set.validate().is_err());
        // An empty or over-long name is refused.
        set.ops[0] = ChangeOp::CreateCollection {
            name: " ".into(),
            sensitivity: Sensitivity::Normal,
            reason: "x".into(),
        };
        assert!(set.validate().is_err());
        set.ops[0] = ChangeOp::CreateCollection {
            name: "x".repeat(crate::collection::MAX_NAME_CHARS + 1),
            sensitivity: Sensitivity::Normal,
            reason: "x".into(),
        };
        assert!(set.validate().is_err());
    }

    /// The page ops validate like every other — the question holds its cap, the
    /// scope holds, and an update never leaves an empty section behind.
    #[test]
    fn the_page_ops_validate() {
        let scope = crate::pages::PageScope::Me;
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(ChangeOp::CreatePage {
            question: "Who am I?".into(),
            scope: scope.clone(),
            built_in: Some(crate::pages::BuiltIn::Me),
            sensitivity: Sensitivity::Normal,
            reason: "built in".into(),
        });
        assert!(set.validate().is_ok());
        // A blank question and an over-long one are refused.
        let mut blank = ChangeSet::new(RunKind::Page, None);
        blank.ops.push(ChangeOp::CreatePage {
            question: " ".into(),
            scope: scope.clone(),
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "x".into(),
        });
        assert!(blank.validate().is_err());
        // A free-text scope holds its cap too.
        let mut long_scope = ChangeSet::new(RunKind::Page, None);
        long_scope.ops.push(ChangeOp::CreatePage {
            question: "q".into(),
            scope: crate::pages::PageScope::Query {
                text: "x".repeat(crate::pages::MAX_QUESTION_CHARS + 1),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "x".into(),
        });
        assert!(long_scope.validate().is_err());
        // An update whose sections hold: one block, one citation.
        let block = crate::pages::PageBlock::new("text", vec![crate::ids::ItemId::new()]);
        let mut update = ChangeSet::new(RunKind::Page, None);
        update.ops.push(ChangeOp::UpdatePage {
            id: crate::ids::PageId::new(),
            question: None,
            sections: vec![crate::pages::PageSection {
                name: "Likes".into(),
                blocks: vec![block],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "refreshed".into(),
        });
        assert!(update.validate().is_ok());
        // An update that empties a section is refused: remove it or fill it.
        let mut empty = ChangeSet::new(RunKind::Page, None);
        empty.ops.push(ChangeOp::UpdatePage {
            id: crate::ids::PageId::new(),
            question: None,
            sections: vec![crate::pages::PageSection {
                name: "Likes".into(),
                blocks: Vec::new(),
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "x".into(),
        });
        assert!(empty.validate().is_err());
        // An update with no sections at all is allowed: a page may be empty — it is
        // created empty, a retraction or a delta can empty it, and the archive flips a
        // quiet page's flag whatever it holds.
        let mut none = ChangeSet::new(RunKind::Page, None);
        none.ops.push(ChangeOp::UpdatePage {
            id: crate::ids::PageId::new(),
            question: None,
            sections: Vec::new(),
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "x".into(),
        });
        assert!(none.validate().is_ok());
    }

    /// `DropEvidence` rides a user run only: every other kind is refused
    /// with the `drop_evidence` field, and a user run passes.
    #[test]
    fn drop_evidence_is_refused_outside_a_user_run() {
        let op = ChangeOp::DropEvidence {
            item: ItemId::new(),
            capture: CaptureId::new(),
            reason: "leftover of an undone run".into(),
        };
        for run in [
            RunKind::Filing,
            RunKind::Check,
            RunKind::Tidy,
            RunKind::WordFix,
            RunKind::Answer,
            RunKind::Import,
            RunKind::Undo,
            RunKind::Page,
        ] {
            let set = ChangeSet {
                run,
                capture: None,
                ops: vec![op.clone()],
                role: None,
                model: None,
            };
            let err = set.validate().expect_err("a model step cannot emit it");
            assert!(
                err.to_string().starts_with("invalid drop_evidence"),
                "{run:?} must be refused: {err}"
            );
        }
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![op],
            role: None,
            model: None,
        };
        assert!(set.validate().is_ok(), "the owner's own run carries it");
    }
}
