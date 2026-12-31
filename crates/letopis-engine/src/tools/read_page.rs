//! The `read_page` tool: reads one standing page from the PAGES index — the
//! model decides when the page about the person, area or user the question names
//! helps (no word triggers in code). The number maps back through
//! [`ToolCtx::numbered_pages`] (rule R12: numbers, never ids), the reads are budgeted
//! like the other tools, and a `Sensitive` page raises the answer's sensitivity.

use super::{Tool, ToolCtx, raise};
use async_trait::async_trait;
use letopis_core::pages::KnowledgePage;
use serde_json::Value;

/// Reads one standing page: `read_page {"number": int}`.
#[derive(Debug, Default)]
pub struct ReadPage;

#[async_trait]
impl Tool for ReadPage {
    fn name(&self) -> &str {
        "read_page"
    }

    fn describe(&self) -> &str {
        "read_page {\"number\": int} — read one page from the PAGES index (its standing \
         question, sections and blocks); use it when the page about the person, area or \
         user the question names would help; at most 3 reads per answer"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let number = args
            .get("number")
            .and_then(Value::as_u64)
            .ok_or("\"number\" must be a whole number")?;
        let n = usize::try_from(number).map_err(|_| "\"number\" must be a whole number")?;
        if n == 0 || n > ctx.numbered_pages.len() {
            return Err(format!(
                "page number {n} is not in the index; the pages are numbered 1..={}",
                ctx.numbered_pages.len()
            ));
        }
        // The budget: checked after the number, so a bad number does not use
        // one up, like the fetch budget.
        {
            let mut left = ctx
                .state
                .pages_left
                .lock()
                .map_err(|_| "the page budget is broken".to_string())?;
            if *left == 0 {
                return Err(
                    "you have used all your page reads for this answer; answer with what you \
                     have"
                        .to_string(),
                );
            }
            *left -= 1;
        }
        let page: KnowledgePage = ctx
            .deps
            .store
            .page(ctx.numbered_pages[n - 1])
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "that page is gone; answer with what you have".to_string())?;
        // The page's sensitivity joins the answer's: its text goes into the
        // next request, which must then be at least this strict.
        raise(ctx, page.sensitivity);
        Ok(render(&page))
    }
}

/// The most the tool result carries, in chars — the same cap the structural pages take
/// in the answer context; over it the page is cut and marked, so
/// one big page cannot fill the answer's context.
pub(super) const MAX_TOOL_PAGE_CHARS: usize = 1500;

/// The page as the tool result: the standing question as a heading, then every block
/// under its section, cut to [`MAX_TOOL_PAGE_CHARS`] with a "(cut)" marker.
fn render(page: &KnowledgePage) -> String {
    let mut out = format!("## {}\n", page.question);
    let mut chars = out.chars().count();
    let mut cut = false;
    'blocks: for section in &page.sections {
        for block in &section.blocks {
            let line = format!("- [{}] {}\n", section.name, block.text);
            if chars + line.chars().count() > MAX_TOOL_PAGE_CHARS {
                cut = true;
                break 'blocks;
            }
            out.push_str(&line);
            chars += line.chars().count();
        }
    }
    if cut {
        out.push_str("(cut)\n");
    }
    out
}
