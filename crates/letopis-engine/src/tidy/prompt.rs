//! Filling the tidy prompt (ARCHITECTURE.md §7): the parts it carries, the lines the
//! numbered items become, and the rendering of the whole file. Pure: no ports.

use super::TEMPLATE;
use crate::error::EngineError;
use crate::{prompt, suspects};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use std::collections::BTreeMap;

/// How much of an item's body goes into its line.
const BODY_CHARS: usize = 150;

/// What the tidy prompt carries, as plain parts: the item lines, the topic rows, the
/// collection rows and the rule-flagged duplicate reasons. The handler fills these from
/// the shown items; a snapshot test can fill them directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TidyPrompt {
    /// One line per shown item, numbers included.
    pub items: Vec<String>,
    /// The topic rows as "topic (count)".
    pub topics: Vec<String>,
    /// The collection rows as "name (N members)".
    pub collections: Vec<String>,
    /// The suspects' reasons, as [`suspects::suspects`] returns them.
    pub suspects: Vec<String>,
}

impl TidyPrompt {
    /// The values that fill the prompt template.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![
            ("items", prompt::section(&self.items)),
            ("topics", prompt::section(&self.topics)),
            ("collections", prompt::section(&self.collections)),
            ("suspects", suspect_section(&self.suspects)),
        ]
    }
}

/// The system and user parts of the tidy prompt, filled with the shown items, the topic
/// list, the collection rows and the rule-flagged suspects.
pub(super) fn render_prompt(
    items: &[Item],
    project_titles: &BTreeMap<ItemId, String>,
    topics: &[String],
    collections: &[String],
) -> Result<(String, String), EngineError> {
    let parts = TidyPrompt {
        items: items
            .iter()
            .enumerate()
            .map(|(index, item)| item_line(index + 1, item, project_titles))
            .collect(),
        topics: topics.to_vec(),
        collections: collections.to_vec(),
        suspects: suspects::suspects(items, &[]),
    };
    prompt::render_split(TEMPLATE, &parts.prompt_values(), "tidy")
}

/// One shown item as a prompt line: `[3] task "Fix the brake light" (project: The car,
/// due 2026-12-10, topics: car) — body`, with the markers the model should respect
/// (confirmed, dormant) and a non-default status.
fn item_line(number: usize, item: &Item, projects: &BTreeMap<ItemId, String>) -> String {
    let mut attrs: Vec<String> = Vec::new();
    if let Some(project) = item.project
        && let Some(title) = projects.get(&project)
    {
        attrs.push(format!("project: {title}"));
    }
    if let Some(due) = item.due {
        attrs.push(format!("due {due}"));
    }
    if !item.topics.is_empty() {
        let topics: Vec<String> = item.topics.iter().map(ToString::to_string).collect();
        attrs.push(format!("topics: {}", topics.join(", ")));
    }
    if item.status != item.kind.default_status() {
        attrs.push(format!("status: {}", item.status.as_str()));
    }
    if item.provenance == letopis_core::item::Provenance::Confirmed {
        attrs.push("confirmed".to_string());
    }
    if item.dormant {
        attrs.push("dormant".to_string());
    }
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!(" ({})", attrs.join(", "))
    };
    let mut line = format!("[{number}] {} \"{}\"{attrs}", item.kind, item.title);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(BODY_CHARS).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    line
}

/// The SUSPECTS block: empty when nothing was flagged, otherwise the header, the reasons
/// and the merge instruction.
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
        "If a suspect pair is the same thing, merge it as a duplicate: keep the better \
         one, remove the other. Keep both only if they are clearly different things.",
    );
    out
}
