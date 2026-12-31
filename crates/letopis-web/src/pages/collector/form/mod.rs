//! The collector page's pure form code: what the posted form
//! means ([`parse_save`]), how one client's object is written as inline TOML
//! ([`inline_table`]), and how the stored `collector` keys become the page's cards
//! ([`client_views`]) and the fingerprint a form carries ([`fingerprint`]).
//! Nothing here reaches a port: [`save`](super::save) writes what [`parse_save`]
//! returns and [`view`](super::view) renders what [`client_views`] returns. The
//! reading of a posted form is [`parse`], the writing of a stored one is [`write`].

mod parse;
mod write;

pub use parse::{client_name_ok, parse_save, posted_has, posted_mode, posted_text};
pub use write::{client_views, empty_fingerprint, fingerprint, inline_table, stored_object};

use std::collections::BTreeMap;

/// The most lines one list field holds.
pub const MAX_LIST_ENTRIES: usize = 200;

/// The most characters one line of a list field holds.
pub const MAX_LIST_CHARS: usize = 500;

/// The largest `max_files` the page writes.
pub const MAX_FILES: i64 = 10_000_000;

/// What a field holds: a yes/no select, a list of lines or a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// One select with three answers: the computer's own file, Yes and No.
    Bool,
    /// One entry per line in a text area.
    List,
    /// A whole number.
    Number,
}

/// One field of a collector card: where it lives in the section, what it holds,
/// the words the page shows above it and the hint under its value.
#[derive(Debug, Clone, Copy)]
pub struct FieldSpec {
    /// The member it belongs to: `firefox` or `folders`.
    pub member: &'static str,
    /// The settings key inside that member: `enabled`, `paths`, …
    pub key: &'static str,
    /// What the field holds.
    pub kind: Kind,
    /// The words the page shows above it, in plain words.
    pub label: &'static str,
    /// The hint under the value: how a list is written,
    /// and for the two lists an empty override means, when it does.
    pub hint: Option<&'static str>,
}

impl FieldSpec {
    /// The form's value field name: `<member>_<key>`.
    #[must_use]
    pub fn name(self) -> String {
        format!("{}_{}", self.member, self.key)
    }

    /// The form's mode field name: `<member>_<key>_mode`.
    #[must_use]
    pub fn mode_name(self) -> String {
        format!("{}_mode", self.name())
    }

    /// The key's own name, as the page's warnings and refusals name it:
    /// `<member>.<key>`.
    #[must_use]
    pub fn path(self) -> String {
        format!("{}.{}", self.member, self.key)
    }
}

/// Every field of a card, in the order the page shows them: the keys of
/// `[collector.<client>.firefox]` and `[collector.<client>.folders]`.
pub const FIELDS: &[FieldSpec] = &[
    FieldSpec {
        member: "firefox",
        key: "enabled",
        kind: Kind::Bool,
        label: "Read Firefox history",
        hint: None,
    },
    FieldSpec {
        member: "firefox",
        key: "exclude_hosts",
        kind: Kind::List,
        label: "Never send these sites",
        hint: Some("One per line, e.g. bank.bg."),
    },
    FieldSpec {
        member: "firefox",
        key: "keep_query",
        kind: Kind::Bool,
        label: "Keep the part of the address after ?",
        hint: None,
    },
    FieldSpec {
        member: "folders",
        key: "enabled",
        kind: Kind::Bool,
        label: "Read folders",
        hint: None,
    },
    FieldSpec {
        member: "folders",
        key: "paths",
        kind: Kind::List,
        label: "Folders to read",
        hint: Some("One per line, e.g. ~/notes."),
    },
    FieldSpec {
        member: "folders",
        key: "exclude",
        kind: Kind::List,
        label: "Skip these names",
        hint: Some("One per line, e.g. build. Empty means none."),
    },
    FieldSpec {
        member: "folders",
        key: "text_extensions",
        kind: Kind::List,
        label: "File endings to read the text of",
        hint: Some("One per line, e.g. md. Empty means none."),
    },
    FieldSpec {
        member: "folders",
        key: "max_files",
        kind: Kind::Number,
        label: "At most this many files",
        hint: None,
    },
    FieldSpec {
        member: "folders",
        key: "follow_symlinks",
        kind: Kind::Bool,
        label: "Follow links to other folders",
        hint: None,
    },
];

/// Which of the two ways a field is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The collector's own file decides; nothing is written for this field.
    #[default]
    Local,
    /// The value in the card is written.
    Set,
}

impl Mode {
    /// The words the option shows: `Use the computer's own file` and `Set here`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Use the computer's own file",
            Self::Set => "Set here",
        }
    }

    /// The mode's value in the posted `<key>_mode` field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Set => "set",
        }
    }

    /// The mode a posted value names: only `set` is `Set`, every other text is
    /// `Local` (the collector's own file wins, as it does without JS).
    #[must_use]
    pub fn from_posted(text: &str) -> Self {
        if text == "set" {
            Self::Set
        } else {
            Self::Local
        }
    }
}

/// One field of a card as the page shows it: the choice its select shows, the
/// text the value input carries and whether the stored value is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field {
    /// Which way the field is set; for a [`Kind::Bool`] field it is [`Mode::Set`]
    /// when [`Field::yes`] is `Some`.
    pub mode: Mode,
    /// The answer of a [`Kind::Bool`] field: `Some(true)` is "Yes", `Some(false)`
    /// is "No" and `None` is the computer's own file.
    pub yes: Option<bool>,
    /// The text of a [`Kind::List`] field (one entry per line) or of a
    /// [`Kind::Number`] field.
    pub text: String,
    /// Whether the stored value is not valid and is ignored (a wrong
    /// type or a key the hub serves only from the file).
    pub ignored: bool,
}

/// One client's card: its name, every field of [`FIELDS`] and the fingerprint of
/// the stored section it was rendered from.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredClient {
    /// The client's name, as the stored key names it.
    pub name: String,
    /// Every field, by [`FieldSpec::name`], in [`FIELDS`] order.
    pub fields: BTreeMap<String, Field>,
    /// The SHA-256 of the stored object's canonical JSON; the form carries it
    /// and the save refuses when it has changed.
    pub fingerprint: String,
}

/// Why a posted form is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormError {
    /// The posted client name is not one this page can write.
    #[error(
        "That client name is not one this page can use: 1 to 40 characters of a-z, 0-9 and '-'"
    )]
    ClientName,
    /// One field's value is refused; `field` is the key's own name, so the page
    /// can mark the field beside it.
    #[error("{message}")]
    Field {
        /// The key's name (`folders.max_files`).
        field: String,
        /// The words for the user.
        message: String,
    },
}

/// The one line above the cards: what the page does, when the
/// collector picks changes up, and what happens when it cannot read its settings.
pub const INTRO: &str = concat!(
    "What each desktop collector reads from its own machine. ",
    "The collector picks changes up on its next run. ",
    "A collector that cannot read its settings sends nothing."
);
