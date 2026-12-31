//! Standing pages for the HTTP API: the list, one page by id and the me page.

use std::collections::BTreeMap;

use jiff::Timestamp;
use letopis_core::ids::{ItemId, PageId};
use letopis_core::item::{Item, Provenance, Sensitivity};
use letopis_core::pages::{KnowledgePage, PageScope};

use crate::deps::Deps;
use crate::error::EngineError;

/// One page in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct PageSummary {
    /// Its id.
    pub id: PageId,
    /// The standing question.
    pub question: String,
    /// The scope key (`me`, `person:<id>`, ...).
    pub scope: String,
    /// When it was last refreshed.
    pub refreshed_at: Option<Timestamp>,
    /// How many blocks it holds.
    pub blocks: usize,
}

/// One block as the API shows it: its text, and whether it is only Letopis's conclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageBlockView {
    /// The block's text.
    pub text: String,
    /// True when the block cites items and every one of them is `Inferred`.
    pub inferred: bool,
}

/// One section of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSectionView {
    /// The section's name.
    pub name: String,
    /// Its blocks, in order.
    pub blocks: Vec<PageBlockView>,
}

/// One page in full.
#[derive(Debug, Clone, PartialEq)]
pub struct PageDetail {
    /// Its id.
    pub id: PageId,
    /// The standing question.
    pub question: String,
    /// The scope key.
    pub scope: String,
    /// The page's version.
    pub version: u32,
    /// When it was last refreshed.
    pub refreshed_at: Option<Timestamp>,
    /// The sections.
    pub sections: Vec<PageSectionView>,
    /// The page as text: `## question`, then `- [section] block` lines, uncut.
    pub text: String,
}

impl PageDetail {
    /// How many blocks the page holds.
    #[must_use]
    pub fn block_count(&self) -> usize {
        self.sections.iter().map(|s| s.blocks.len()).sum()
    }
}

/// Whether this client may read the page: not archived, and an untrusted client never
/// reads a `Sensitive` one.
fn readable(page: &KnowledgePage, trusted: bool) -> bool {
    !page.archived && (trusted || page.sensitivity != Sensitivity::Sensitive)
}

/// The live pages, newest update first. An untrusted client never sees a `Sensitive` page.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn page_list(deps: &Deps, trusted: bool) -> Result<Vec<PageSummary>, EngineError> {
    Ok(deps
        .store
        .list_pages(false)
        .await?
        .into_iter()
        .filter(|page| readable(page, trusted))
        .map(|page| PageSummary {
            id: page.id,
            question: page.question.clone(),
            scope: page.scope.scope_key(),
            refreshed_at: page.refreshed_at,
            blocks: page.sections.iter().map(|s| s.blocks.len()).sum(),
        })
        .collect())
}

/// One page by id, or the me page when `id` is `None`. `None` when there is no such page,
/// it is archived, or (for an untrusted client) it is `Sensitive`: all look alike.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn page(
    deps: &Deps,
    id: Option<PageId>,
    trusted: bool,
) -> Result<Option<PageDetail>, EngineError> {
    let found = match id {
        Some(id) => deps.store.page(id).await?,
        None => deps.store.page_by_scope(&PageScope::Me).await?,
    };
    match found {
        Some(page) if readable(&page, trusted) => Ok(Some(detail(deps, &page).await?)),
        _ => Ok(None),
    }
}

/// The page with each block's `inferred` flag worked out from the items it cites.
pub(super) async fn detail(deps: &Deps, page: &KnowledgePage) -> Result<PageDetail, EngineError> {
    let mut cited: Vec<ItemId> = page
        .sections
        .iter()
        .flat_map(|s| s.blocks.iter().flat_map(|b| b.based_on.iter().copied()))
        .collect();
    cited.sort();
    cited.dedup();
    let items: BTreeMap<ItemId, Item> = deps
        .store
        .items_by_id(&cited)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut text = format!("## {}\n", page.question);
    let sections = page
        .sections
        .iter()
        .map(|section| PageSectionView {
            name: section.name.clone(),
            blocks: section
                .blocks
                .iter()
                .map(|block| {
                    text.push_str(&format!("- [{}] {}\n", section.name, block.text));
                    PageBlockView {
                        text: block.text.clone(),
                        inferred: !block.based_on.is_empty()
                            && block.based_on.iter().all(|id| {
                                items
                                    .get(id)
                                    .is_some_and(|i| i.provenance == Provenance::Inferred)
                            }),
                    }
                })
                .collect(),
        })
        .collect();
    Ok(PageDetail {
        id: page.id,
        question: page.question.clone(),
        scope: page.scope.scope_key(),
        version: page.version,
        refreshed_at: page.refreshed_at,
        sections,
        text,
    })
}
