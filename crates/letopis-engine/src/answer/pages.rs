//! Pages in the answer context: the pages of the people and projects the
//! context already shows ride along at the top — by id, structurally, never a word
//! match — and every other live page sits in a short PAGES index
//! the model reads with `read_page` when it decides the page helps. Pages count
//! toward the context's token budget.

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::ids::PageId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::pages::{KnowledgePage, PageScope};
use std::collections::HashSet;

/// Most structural pages shown at the top (bounded; the context order decides which).
const MAX_STRUCTURAL: usize = 3;
/// The most a structural page adds to the context, in chars (about 500 tokens); over
/// it the page stops being shown whole.
const MAX_PAGE_CHARS: usize = 1500;
/// Most pages the index lists (bounded; newest update first).
const MAX_INDEX: usize = 20;

/// One page in the PAGES index, numbered from 1 by its position.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberedPage {
    /// Its id.
    pub id: PageId,
    /// Its standing question, as shown.
    pub question: String,
}

/// What the answer context gets from the pages: the structural blocks (top of the
/// context), the sensitivity they raise and the index for `read_page`.
#[derive(Debug, Default)]
pub struct PagePass {
    /// The structural pages' rendered blocks.
    pub structural: Vec<String>,
    /// The strictest sensitivity of the structural pages.
    pub sensitivity: Sensitivity,
    /// The PAGES index (read via `read_page`).
    pub index: Vec<NumberedPage>,
}

/// The pages pass over the context's items: the pages of every person and project
/// item it holds (a question naming a person puts that person's page at the
/// top — structurally, by id), and the index of the live pages the structural pass
/// did not already show. `base` is the request's sensitivity before the pages: a
/// `Sensitive` page's question never enters the index of a Normal request — the
/// question itself can be personal, and the index is plain text.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn pass(deps: &Deps, items: &[Item], base: Sensitivity) -> Result<PagePass, EngineError> {
    let mut structural = Vec::new();
    let mut sensitivity = Sensitivity::Normal;
    let mut shown_keys: HashSet<String> = HashSet::new();
    for item in items {
        if structural.len() >= MAX_STRUCTURAL {
            break;
        }
        let scope = match item.kind {
            ItemKind::Person => PageScope::Person { item: item.id },
            ItemKind::Project => PageScope::Project { item: item.id },
            _ => continue,
        };
        let Some(page) = deps.store.page_by_scope(&scope).await? else {
            continue;
        };
        shown_keys.insert(page.scope.scope_key());
        sensitivity = sensitivity.stricter(page.sensitivity);
        structural.push(render(&page));
    }
    // The index: every live page the structural pass did not already show, minus the
    // `Sensitive` pages a Normal request may not see. The
    // structural pass may have raised the request already, so the strictness it found
    // joins the base.
    let request = base.stricter(sensitivity);
    let index = deps
        .store
        .list_pages(false)
        .await?
        .into_iter()
        .filter(|page| !shown_keys.contains(&page.scope.scope_key()))
        .filter(|page| {
            request == Sensitivity::Sensitive || page.sensitivity != Sensitivity::Sensitive
        })
        .take(MAX_INDEX)
        .map(|page| NumberedPage {
            id: page.id,
            question: page.question.clone(),
        })
        .collect();
    Ok(PagePass {
        structural,
        sensitivity,
        index,
    })
}

/// One page as the context shows it: the standing question as a heading, then every
/// block under its section, cut to [`MAX_PAGE_CHARS`]. The items behind the blocks
/// are in the change log; the answer cites them by title from KNOWLEDGE.
fn render(page: &KnowledgePage) -> String {
    let mut out = format!("## {}\n", page.question);
    let mut chars = out.chars().count();
    'blocks: for section in &page.sections {
        for block in &section.blocks {
            let line = format!("- [{}] {}\n", section.name, block.text);
            if chars + line.chars().count() > MAX_PAGE_CHARS {
                break 'blocks;
            }
            out.push_str(&line);
            chars += line.chars().count();
        }
    }
    out
}
