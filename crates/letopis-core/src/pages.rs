//! Standing pages: Letopis's own derived views — a standing question plus the
//! scope it answers over, filled with blocks that cite the items behind them.
//!
//! A page is **not** knowledge and never changes an item: it updates without cards
//! (still holds — the morning line says what changed) and every change travels
//! through the change log as a `page` run, so it is logged and undoable like any
//! other change. Only two kinds of page are built in — a person page and the
//! owner's own "me" page; every other page exists because the
//! dream proposed it from a pattern and the user accepted it. No page kind, page
//! name, section list or category is fixed in code: sections are chosen by the model
//! for the page's question, and scopes are searches the engine can re-run.

mod retract;

use crate::error::DomainError;
use crate::ids::ItemId;
use crate::item::{MAX_TITLE_CHARS, Sensitivity, Topic};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub use retract::{Retraction, retract};

/// Longest a page's standing question may be (short facts, R13).
pub const MAX_QUESTION_CHARS: usize = 300;
/// Longest a section name may be — the title cap, since a name is a short title.
pub const MAX_SECTION_NAME_CHARS: usize = MAX_TITLE_CHARS;
/// Longest one block's text may be (short facts, R13).
pub const MAX_BLOCK_TEXT_CHARS: usize = 300;
/// Most sections one page may hold.
pub const MAX_SECTIONS: usize = 10;
/// Most blocks one section may hold.
pub const MAX_BLOCKS_PER_SECTION: usize = 20;
/// Most blocks a page may hold in total.
pub const MAX_BLOCKS: usize = 60;
/// Most items one block may cite.
pub const MAX_BASED_ON: usize = 20;
/// The `kv` key of the user's Person item: the "me" page's subject, marked when the
/// quick pass first files a fact about the user. Bookkeeping, not knowledge.
pub const ME_OWNER_KEY: &str = "me:owner";

/// The built-in kinds of page: a person page, created once a
/// person has enough items about them, and the user's own "me" page. Every other
/// page the dream proposes carries no built-in kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltIn {
    /// A page about one person.
    Person,
    /// The user's own page.
    Me,
}

impl BuiltIn {
    /// The name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Me => "me",
        }
    }

    /// Parses [`BuiltIn::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [Self::Person, Self::Me]
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DomainError::invalid("built_in", format!("unknown kind {s:?}")))
    }
}

/// Who put a page in the archive: the dream archives by
/// state — a quiet scope — and un-archives only pages it archived itself; the user's
/// archive stays until the user says otherwise. `None` on a live page, and on a page
/// archived before the column existed: nobody's to un-archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveBy {
    /// The user, from `/page archive`.
    Owner,
    /// The dream, by state.
    Dream,
}

impl ArchiveBy {
    /// The name used in the database.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Dream => "dream",
        }
    }

    /// Parses [`ArchiveBy::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [Self::Owner, Self::Dream]
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DomainError::invalid("archived_by", format!("unknown {s:?}")))
    }
}

/// What a page is a standing question about: a scope the engine can re-run. The
/// scope is a search, not a category — the engine collects the items it covers from
/// the live data every time it refreshes the page.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PageScope {
    /// The items about one person: theirs, and the ones linked to them.
    Person {
        /// The person item.
        item: ItemId,
    },
    /// The items of one project.
    Project {
        /// The project item.
        item: ItemId,
    },
    /// The items with one topic.
    Topic {
        /// The topic.
        topic: Topic,
    },
    /// The items waiting on one condition ("money", "a sale").
    WaitingOn {
        /// The condition, exactly as items carry it.
        value: String,
    },
    /// The items a free-text question matches: the user asked for a page in their
    /// own words, and the question is the search.
    Query {
        /// The question, in the user's words.
        text: String,
    },
    /// The items about the user (the built-in "me" page).
    Me,
}

impl PageScope {
    /// The canonical key of the scope: what the `pages` table's unique index holds, so
    /// one scope holds one page. Stable across stores.
    #[must_use]
    pub fn scope_key(&self) -> String {
        match self {
            Self::Person { item } => format!("person:{item}"),
            Self::Project { item } => format!("project:{item}"),
            Self::Topic { topic } => format!("topic:{}", topic.as_str()),
            Self::WaitingOn { value } => format!("waiting:{value}"),
            Self::Query { text } => format!("query:{text}"),
            Self::Me => "me".to_string(),
        }
    }

    /// Checks the scope's own rules: a free-text value is not blank and not over the
    /// question cap (it goes into prompts and file names).
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for a blank or over-long value.
    pub fn validate(&self) -> Result<(), DomainError> {
        let value = match self {
            Self::WaitingOn { value } | Self::Query { text: value } => value.as_str(),
            Self::Person { .. } | Self::Project { .. } | Self::Topic { .. } | Self::Me => {
                return Ok(());
            }
        };
        if value.trim().is_empty() {
            return Err(DomainError::invalid("scope", "the value is empty"));
        }
        if value.chars().count() > MAX_QUESTION_CHARS {
            return Err(DomainError::invalid(
                "scope",
                format!("the value is over {MAX_QUESTION_CHARS} characters"),
            ));
        }
        Ok(())
    }
}

/// One block of a page: one piece of text, citing the items it is based on. The ids
/// were validated against the items shown when the page was built (rule R12) and are
/// re-checked at every refresh; when they die, [`retract`] acts on the block in code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageBlock {
    /// Its id, new per block: `replace_block` and `remove_block` name it.
    pub id: crate::ids::BlockId,
    /// The text, at most [`MAX_BLOCK_TEXT_CHARS`], not blank.
    pub text: String,
    /// The items the block stands on, at least one, at most [`MAX_BASED_ON`].
    pub based_on: Vec<ItemId>,
    /// Set in code when a cited item died and others are still live: the next refresh
    /// revises or removes the block (retraction without a model call).
    pub flagged: bool,
}

impl PageBlock {
    /// A new block with a fresh id.
    #[must_use]
    pub fn new(text: impl Into<String>, based_on: Vec<ItemId>) -> Self {
        Self {
            id: crate::ids::BlockId::new(),
            text: text.into(),
            based_on,
            flagged: false,
        }
    }

    /// How many of the cited items are in `ids`.
    pub fn cited(&self, ids: &HashSet<ItemId>) -> usize {
        self.based_on.iter().filter(|id| ids.contains(id)).count()
    }
}

/// One section of a page. The name is chosen by the model for the page's question —
/// nothing is fixed in code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageSection {
    /// The name, at most [`MAX_SECTION_NAME_CHARS`], not blank.
    pub name: String,
    /// The blocks, at most [`MAX_BLOCKS_PER_SECTION`], in order.
    pub blocks: Vec<PageBlock>,
}

/// A standing page: a question, the scope it answers over, and the sections answering
/// it. Derived view, not knowledge: it never changes an item, and every change is a
/// logged `page` run the change log can undo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnowledgePage {
    /// Its id.
    pub id: crate::ids::PageId,
    /// The standing question, at most [`MAX_QUESTION_CHARS`].
    pub question: String,
    /// What it answers over.
    pub scope: PageScope,
    /// The built-in kind (person, me); `None` for a page the dream proposed.
    pub built_in: Option<BuiltIn>,
    /// The sections, in order, at most [`MAX_SECTIONS`].
    pub sections: Vec<PageSection>,
    /// The strictest sensitivity of everything it was built from: the page never
    /// reaches a looser request or the vault than its strictest block.
    pub sensitivity: Sensitivity,
    /// Archived: kept and searchable, read by answers about the past, shown under
    /// "Archive" in the vault. A non-built-in page comes back by itself when a new
    /// open item enters its scope; a person page comes back when its person is no
    /// longer removed; the me page is never archived automatically.
    pub archived: bool,
    /// Who archived it: the dream un-archives only its own; the
    /// owner's archive stays until the user says otherwise. `None` on a live page.
    #[serde(default)]
    pub archived_by: Option<ArchiveBy>,
    /// When it was last refreshed; `None` until the first build.
    pub refreshed_at: Option<Timestamp>,
    /// The version, bumped by every change; the change log holds the history for undo.
    pub version: u32,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl KnowledgePage {
    /// A page as the `CreatePage` op makes it: empty, unarchived, never refreshed,
    /// version 1 — the first refresh fills it.
    #[must_use]
    pub fn new_empty(
        question: String,
        scope: PageScope,
        built_in: Option<BuiltIn>,
        sensitivity: Sensitivity,
        at: Timestamp,
    ) -> Self {
        Self {
            id: crate::ids::PageId::new(),
            question,
            scope,
            built_in,
            sections: Vec::new(),
            sensitivity,
            archived: false,
            archived_by: None,
            refreshed_at: None,
            version: 1,
            created_at: at,
            updated_at: at,
        }
    }

    /// How many blocks the page holds in all.
    #[must_use]
    pub fn block_count(&self) -> usize {
        self.sections.iter().map(|s| s.blocks.len()).sum()
    }

    /// Every item the page cites, sorted and deduplicated.
    #[must_use]
    pub fn cited_items(&self) -> Vec<ItemId> {
        let mut ids: Vec<ItemId> = self
            .sections
            .iter()
            .flat_map(|s| s.blocks.iter())
            .flat_map(|b| b.based_on.iter().copied())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The items a page is about and cites: its scope's person or project, and every
    /// item its sections' blocks stand on. A topic, a condition, a question and the
    /// me scope name no item.
    #[must_use]
    pub fn named_items(&self) -> Vec<ItemId> {
        let scope = match self.scope {
            PageScope::Person { item } | PageScope::Project { item } => vec![item],
            PageScope::Topic { .. }
            | PageScope::WaitingOn { .. }
            | PageScope::Query { .. }
            | PageScope::Me => Vec::new(),
        };
        scope.into_iter().chain(self.cited_items()).collect()
    }

    /// The state as a before-image holds it: everything an `UpdatePage` can
    /// change, plus what restoring needs. Both stores serialize this into the change
    /// log, so undo puts the page back whole.
    #[must_use]
    pub fn state(&self) -> PageState {
        PageState {
            question: self.question.clone(),
            scope: self.scope.clone(),
            built_in: self.built_in,
            sections: self.sections.clone(),
            sensitivity: self.sensitivity,
            archived: self.archived,
            archived_by: self.archived_by,
            refreshed_at: self.refreshed_at,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// A page's state as the change log's before-image holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageState {
    /// The standing question.
    pub question: String,
    /// The scope.
    pub scope: PageScope,
    /// The built-in kind, when there is one.
    pub built_in: Option<BuiltIn>,
    /// The sections.
    pub sections: Vec<PageSection>,
    /// The strictest sensitivity of everything cited.
    pub sensitivity: Sensitivity,
    /// The archive flag.
    pub archived: bool,
    /// Who archived it; `None` on a live page. `default` so a
    /// before-image written before the column still parses.
    #[serde(default)]
    pub archived_by: Option<ArchiveBy>,
    /// The refresh time.
    pub refreshed_at: Option<Timestamp>,
    /// The version.
    pub version: u32,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// Validates a page's question and sections against the caps (R13), as the change
/// set's validation calls it for a `CreatePage` or `UpdatePage` op.
///
/// # Errors
///
/// [`DomainError::Invalid`] for a blank or over-long question or section name, a
/// blank or over-long block text, no cited items, or too many sections or blocks.
pub fn validate_content(question: &str, sections: &[PageSection]) -> Result<(), DomainError> {
    let question = question.trim();
    if question.is_empty() {
        return Err(DomainError::invalid("question", "a page needs a question"));
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(DomainError::invalid(
            "question",
            format!("over {MAX_QUESTION_CHARS} characters"),
        ));
    }
    if sections.len() > MAX_SECTIONS {
        return Err(DomainError::invalid(
            "sections",
            format!("{} sections, at most {MAX_SECTIONS}", sections.len()),
        ));
    }
    let mut blocks = 0usize;
    for section in sections {
        let name = section.name.trim();
        if name.is_empty() {
            return Err(DomainError::invalid("section", "a section needs a name"));
        }
        if name.chars().count() > MAX_SECTION_NAME_CHARS {
            return Err(DomainError::invalid(
                "section",
                format!("name over {MAX_SECTION_NAME_CHARS} characters"),
            ));
        }
        if section.blocks.len() > MAX_BLOCKS_PER_SECTION {
            return Err(DomainError::invalid(
                "section",
                format!(
                    "{} blocks, at most {MAX_BLOCKS_PER_SECTION}",
                    section.blocks.len()
                ),
            ));
        }
        for block in &section.blocks {
            blocks += 1;
            if block.text.trim().is_empty() {
                return Err(DomainError::invalid("block", "a block needs its text"));
            }
            if block.text.chars().count() > MAX_BLOCK_TEXT_CHARS {
                return Err(DomainError::invalid(
                    "block",
                    format!("text over {MAX_BLOCK_TEXT_CHARS} characters"),
                ));
            }
            if block.based_on.is_empty() {
                return Err(DomainError::invalid("block", "a block cites no items"));
            }
            if block.based_on.len() > MAX_BASED_ON {
                return Err(DomainError::invalid(
                    "block",
                    format!(
                        "{} cited items, at most {MAX_BASED_ON}",
                        block.based_on.len()
                    ),
                ));
            }
        }
    }
    if blocks > MAX_BLOCKS {
        return Err(DomainError::invalid(
            "blocks",
            format!("{blocks} blocks, at most {MAX_BLOCKS}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
