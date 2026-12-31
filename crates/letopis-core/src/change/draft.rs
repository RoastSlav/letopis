//! The drafts inside a change set: a new item ([`ItemDraft`], with its import-only
//! [`ImportInfo`]) and the fields to change on an existing one ([`ItemPatch`]).

use super::ItemRef;
use crate::error::DomainError;
use crate::ids::CaptureId;
use crate::item::{
    ItemKind, ItemStatus, Origin, Provenance, Sensitivity, Strength, Topic, validate_fields,
};
use crate::repeat::{Repeat, validate_repeat};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// Import-only extras on a `Create`: the times the imported row had, and the capture
/// it came from. Only `RunKind::Import` may carry these — `ChangeSet::validate` refuses them
/// on every other run, so no model or user run can backdate an item or claim a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportInfo {
    /// The item's original creation time, from the imported row.
    pub created_at: Timestamp,
    /// The imported row's own update time; its creation time when the row has none.
    pub updated_at: Timestamp,
    /// The capture the item came from, when the row named one.
    pub capture: Option<CaptureId>,
}

/// A new item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemDraft {
    /// What it is.
    pub kind: ItemKind,
    /// Short name.
    pub title: String,
    /// Details.
    pub body: String,
    /// A link.
    pub url: Option<String>,
    /// A price as written.
    pub price: Option<String>,
    /// Status; `None` means the kind's default.
    pub status: Option<ItemStatus>,
    /// Intentions only.
    pub strength: Option<Strength>,
    /// A time anchor.
    pub due: Option<Date>,
    /// The time of day of the anchor, local wall time, when the message said one.
    #[serde(default)]
    pub due_time: Option<jiff::civil::Time>,
    /// When the user got it, for things.
    #[serde(default)]
    pub acquired: Option<Date>,
    /// Until when its warranty runs, for things.
    #[serde(default)]
    pub warranty_until: Option<Date>,
    /// How often the date comes back; `None` for a one-off date. A repeat
    /// needs the anchor (`due`).
    #[serde(default)]
    pub repeat: Option<Repeat>,
    /// A condition it waits on.
    pub waiting_on: Option<String>,
    /// Other names it goes by; the store normalizes them (trim, cap, de-dup)
    /// before writing, and [`ItemDraft::validate`] checks the caps.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Its project.
    pub project: Option<ItemRef>,
    /// Who it is for or about.
    pub person: Option<ItemRef>,
    /// Subject tags.
    pub topics: Vec<Topic>,
    /// Who says so.
    pub provenance: Provenance,
    /// Said or imported.
    pub origin: Origin,
    /// Dormant (imports start dormant).
    pub dormant: bool,
    /// May it leave local processing.
    pub sensitivity: Sensitivity,
    /// Import-only: the imported row's times and capture link. `None` for every
    /// other run; `ChangeSet::validate` refuses it outside `RunKind::Import`.
    #[serde(default)]
    pub import: Option<ImportInfo>,
}

impl ItemDraft {
    /// A minimal draft: the given kind and title, everything else empty or default, provenance
    /// `Extracted`, origin `Said`.
    pub fn new(kind: ItemKind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            body: String::new(),
            url: None,
            price: None,
            status: None,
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
            sensitivity: Sensitivity::Normal,
            import: None,
        }
    }

    /// Checks the field rules ([`validate_fields`]) plus the repeat rules: a
    /// repeating draft keeps its anchor date, and the aliases hold their caps.
    pub fn validate(&self) -> Result<(), DomainError> {
        let status = self.status.unwrap_or_else(|| self.kind.default_status());
        validate_fields(self.kind, &self.title, status, self.strength, &self.topics)?;
        crate::aliases::validate(&self.aliases)?;
        validate_repeat(self.repeat.as_ref(), self.due)?;
        if self.due_time.is_some() && self.due.is_none() {
            return Err(DomainError::invalid(
                "due_time",
                "a time of day needs a date",
            ));
        }
        Ok(())
    }
}

/// Fields to change on an existing item. `None` leaves a field alone; for optional fields,
/// `Some(None)` clears it.
///
/// The wire format lives in the `patch_wire` module: the double-option
/// fields tell unchanged from cleared, new patches carry a `"v": 2` marker, and old rows
/// read the old way (`null` = unchanged).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemPatch {
    /// New kind (the tidy pass refiling a note as a task).
    pub kind: Option<ItemKind>,
    /// New title.
    pub title: Option<String>,
    /// New details (a full rewrite as the current truth, not an append).
    pub body: Option<String>,
    /// New or cleared link.
    pub url: Option<Option<String>>,
    /// New or cleared price.
    pub price: Option<Option<String>>,
    /// New status.
    pub status: Option<ItemStatus>,
    /// New or cleared strength.
    pub strength: Option<Option<Strength>>,
    /// New or cleared anchor.
    pub due: Option<Option<jiff::civil::Date>>,
    /// New or cleared time of day of the anchor. Clearing the anchor date without
    /// setting a time clears the time too ([`apply_patch`](super::apply_patch)).
    pub due_time: Option<Option<jiff::civil::Time>>,
    /// New or cleared acquisition date, for things.
    pub acquired: Option<Option<jiff::civil::Date>>,
    /// New or cleared warranty end, for things.
    pub warranty_until: Option<Option<jiff::civil::Date>>,
    /// New or cleared recurrence.
    pub repeat: Option<Option<Repeat>>,
    /// New or cleared condition.
    pub waiting_on: Option<Option<String>>,
    /// Replacement aliases; `None` leaves them alone, `Some(vec![])` clears.
    /// The store normalizes the list before writing it.
    pub aliases: Option<Vec<String>>,
    /// New or cleared project.
    pub project: Option<Option<ItemRef>>,
    /// New or cleared person.
    pub person: Option<Option<ItemRef>>,
    /// Replacement topics.
    pub topics: Option<Vec<Topic>>,
    /// New provenance (a user answer makes it `Confirmed`).
    pub provenance: Option<Provenance>,
    /// Wake or put to sleep.
    pub dormant: Option<bool>,
    /// New sensitivity: the filing model may only raise it; the user may lower it.
    pub sensitivity: Option<Sensitivity>,
}

impl ItemPatch {
    /// Whether the patch changes nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
