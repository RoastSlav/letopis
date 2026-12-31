//! Filling the check prompt (ARCHITECTURE.md §7): the parts it carries, the lines the
//! numbered items become, and the rendering of the whole file. Pure: no ports.

use super::{BODY_CHARS, Shown, TEMPLATE, Tag};
use crate::{error::EngineError, prompt, suspects};
use letopis_core::item::Item;

/// What the check prompt carries, as plain parts: the message, the lines for the changed
/// items, the lines for the related stored items and the rule-flagged duplicate reasons.
/// The handler fills these from the shown items; a snapshot test can fill them directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckPrompt {
    /// The message the checker reads.
    pub message: String,
    /// One line per changed item, numbers included.
    pub changes: Vec<String>,
    /// One line per related stored item, numbers included.
    pub stored: Vec<String>,
    /// The suspects' reasons, as [`suspects::suspects`] returns them.
    pub suspects: Vec<String>,
}

impl CheckPrompt {
    /// The values that fill the prompt template.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![
            ("message", self.message.clone()),
            ("changes", self.changes.join("\n")),
            (
                "stored",
                if self.stored.is_empty() {
                    "(none)".to_string()
                } else {
                    self.stored.join("\n")
                },
            ),
            ("suspects", suspect_section(&self.suspects)),
        ]
    }
}

/// The system and user parts of the check prompt, filled with the message, the changes,
/// the stored items and the rule-flagged suspects.
pub(super) fn render_prompt(
    message: &str,
    shown: &[Shown],
) -> Result<(String, String), EngineError> {
    let changed: Vec<&Shown> = shown.iter().filter(|s| s.tag != Tag::Stored).collect();
    let stored: Vec<&Shown> = shown.iter().filter(|s| s.tag == Tag::Stored).collect();
    let changed_items: Vec<Item> = changed.iter().map(|s| s.item.clone()).collect();
    let stored_items: Vec<Item> = stored.iter().map(|s| s.item.clone()).collect();
    let parts = CheckPrompt {
        message: message.to_string(),
        changes: changed.iter().map(|s| change_line(s)).collect(),
        stored: stored.iter().map(|s| stored_line(s)).collect(),
        suspects: suspects::suspects(&changed_items, &stored_items),
    };
    prompt::render_split(TEMPLATE, &parts.prompt_values(), "check")
}

/// One changed item as a prompt line: `[1] NEW [task] "Title" — body`, with the earlier
/// version under updates.
fn change_line(shown: &Shown) -> String {
    let tag = match shown.tag {
        Tag::New => "NEW",
        Tag::Updated => "UPDATED",
        Tag::Stored => "",
    };
    let mut line = format!(
        "[{}] {tag} [{}] \"{}\" — {}",
        shown.number,
        shown.item.kind,
        shown.item.title,
        body_or_none(&shown.item)
    );
    if let Some(before) = &shown.before {
        line.push_str(&format!(
            "\n    earlier version: [{}] \"{}\" — {}",
            shown.number,
            before.title,
            body_or_none(before)
        ));
    }
    line
}

/// The STORED line for one related item: `[3] [task] "Title" — body`.
fn stored_line(shown: &Shown) -> String {
    format!(
        "[{}] [{}] \"{}\" — {}",
        shown.number,
        shown.item.kind,
        shown.item.title,
        body_or_none(&shown.item)
    )
}

/// An item's body for its line, or "(no details)" when it is empty.
fn body_or_none(item: &Item) -> String {
    let body = item.body.trim();
    if body.is_empty() {
        return "(no details)".to_string();
    }
    let cut: String = body.chars().take(BODY_CHARS).collect();
    cut.replace('\n', " ")
}

/// The SUSPECTS block: empty when nothing was flagged, otherwise the header, the
/// reasons and the merge instruction.
fn suspect_section(reasons: &[String]) -> String {
    if reasons.is_empty() {
        return String::new();
    }
    let mut out =
        String::from("\nSUSPECTS (flagged by rule as possible duplicates; decide each):\n");
    for reason in reasons {
        out.push_str(reason);
        out.push('\n');
    }
    out.push_str(
        "If a suspect pair is the same thing, merge it: give the kept item the combined \
         title and details, and remove the NEW one. Keep both only if they are clearly \
         different things.",
    );
    out
}
