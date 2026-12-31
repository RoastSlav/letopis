//! The `expand` tool: the answer step can read the original message(s)
//! behind a numbered item — the item's captures — when the item's line does not carry
//! the detail the question needs. The model refers to items by their numbers only
//! (rule R12); reading a
//! stricter capture raises the answer's sensitivity.

use super::{Tool, ToolCtx, raise};
use async_trait::async_trait;
use serde_json::Value;

/// The most original messages read for one item: bounded, like the other reads.
const MAX_EXPAND_CAPTURES: usize = 3;
/// Longest original message kept, char-safe (rule R13).
const EXPAND_TEXT_CAP: usize = 2000;

/// Reads the original capture text behind a numbered item: `expand {"number": int}`.
#[derive(Debug, Default)]
pub struct Expand;

#[async_trait]
impl Tool for Expand {
    fn name(&self) -> &str {
        "expand"
    }

    fn describe(&self) -> &str {
        "expand {\"number\": int} — read the original message(s) behind a numbered \
         knowledge item (what the user actually said); use it when the item's line does \
         not carry the detail you need"
    }

    async fn call(&self, args: &Value, ctx: &ToolCtx) -> Result<String, String> {
        let number = args
            .get("number")
            .and_then(Value::as_u64)
            .ok_or("\"number\" must be a whole item number")?;
        let position = usize::try_from(number)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or("the number is out of range")?;
        // The lock ends before the await (the guard is not `Send`): the block scopes
        // it, like `fetch_page`'s URL and budget checks.
        let id = {
            let items = ctx
                .numbered_items
                .lock()
                .map_err(|_| "the item record is broken".to_string())?;
            let Some(id) = items.get(position).copied() else {
                return Err(
                    "that number is not in the knowledge shown; use a number from KNOWLEDGE"
                        .to_string(),
                );
            };
            id
        };
        let found = ctx
            .deps
            .store
            .items_by_id(&[id])
            .await
            .map_err(|e| format!("could not read the item: {e}"))?;
        let Some(item) = found.first() else {
            return Err("that item is not in the store any more".to_string());
        };
        if item.captures.is_empty() {
            return Ok(format!(
                "no original message is stored behind \"{}\"; answer from the item's line",
                item.title
            ));
        }
        let mut out = format!("the original message(s) behind \"{}\":", item.title);
        for capture_id in item.captures.iter().take(MAX_EXPAND_CAPTURES) {
            let capture = ctx
                .deps
                .store
                .capture(*capture_id)
                .await
                .map_err(|e| format!("could not read a capture: {e}"))?;
            let Some(capture) = capture else {
                continue;
            };
            // reading a stricter capture raises the answer's sensitivity, so a
            // `Sensitive` message never reaches a later cloud request unlabelled.
            raise(ctx, capture.input.sensitivity);
            let typed = capture.input.raw_text.trim();
            let text = if typed.is_empty() {
                capture
                    .enrichment
                    .transcript
                    .as_deref()
                    .unwrap_or("")
                    .trim()
            } else {
                typed
            };
            let cut: String = text.chars().take(EXPAND_TEXT_CAP).collect();
            out.push_str(&format!("\n- {cut}"));
        }
        Ok(out)
    }
}
