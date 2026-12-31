//! What the check did, as chat words: a kind and a title, never the model's reasoning.

use crate::layout::{bold, small};

/// What kind of fix the check made to an item. The model's own reasoning is not shown in
/// the chat; it stays in the change log (the run's reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    /// An updated item's body was put back to its earlier version.
    Restored,
    /// The title or the details were rewritten.
    Corrected,
    /// A new fact was added as its own line.
    Added,
    /// A duplicate the filing created was removed.
    Removed,
    /// A removal met the wait of an item waiting for it.
    WaitMet,
}

/// One thing the check did: a kind and the item's title. The chat and the CLI say it with
/// the same phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckNote {
    /// What was done.
    pub kind: CheckKind,
    /// The item's title (after the fix).
    pub title: String,
}

impl CheckNote {
    /// The note as a phrase, the title in bold: `restored **Home Furnishing**`.
    #[must_use]
    pub fn phrase(&self) -> String {
        let title = bold(&self.title);
        match self.kind {
            CheckKind::Restored => format!("restored {title}"),
            CheckKind::Corrected => format!("corrected {title}"),
            CheckKind::Added => format!("added to {title}"),
            CheckKind::Removed => format!("removed the duplicate {title}"),
            CheckKind::WaitMet => format!("wait met for {title}"),
        }
    }

    /// The note as the small-text line the chat and the CLI show:
    /// `-# check: restored **Home Furnishing**`.
    #[must_use]
    pub fn line(&self) -> String {
        small(&format!("check: {}", self.phrase()))
    }
}
