//! The me page's excerpt: what the filing already knows about the user, cut to a cap,
//! so "my brother" and "my car" resolve.

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::item::Sensitivity;
use letopis_core::pages::PageScope;

/// The me-page excerpt's cap, in chars — about 300 tokens: context for
/// resolving "my brother", "my car", never a trigger.
const ME_EXCERPT_CHARS: usize = 1200;

/// The me page's blocks, cut to the excerpt cap (about 300 tokens): what the filing
/// already knows about the user, so "my brother" and "my car" resolve.
/// Empty when there is no me page yet — the first night's dream makes it. The page's
/// sensitivity rides along: a Sensitive me page keeps the request local.
///
/// # Errors
///
/// [`EngineError::Store`] when the page read fails.
pub(super) async fn me_excerpt(deps: &Deps) -> Result<(Vec<String>, Sensitivity), EngineError> {
    let Some(page) = deps.store.page_by_scope(&PageScope::Me).await? else {
        return Ok((Vec::new(), Sensitivity::Normal));
    };
    let mut blocks = Vec::new();
    let mut chars = 0;
    for section in &page.sections {
        for block in &section.blocks {
            let len = block.text.chars().count();
            if chars + len > ME_EXCERPT_CHARS {
                return Ok((blocks, page.sensitivity));
            }
            blocks.push(block.text.clone());
            chars += len;
        }
    }
    Ok((blocks, page.sensitivity))
}
