//! Filling the knowledge-dream prompt (ARCHITECTURE.md §7): the numbered item lines and
//! the rendering of the whole file. Pure: no ports.

use super::TEMPLATE;
use crate::error::EngineError;
use crate::prompt;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, MAX_TITLE_CHARS, Provenance};
use std::collections::{BTreeMap, BTreeSet};

/// How much of an item's body goes into its line.
const BODY_CHARS: usize = 150;

/// What the knowledge-dream prompt carries, as plain parts: the item lines. The handler
/// fills these from the shown items; a snapshot test can fill them directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnowledgePrompt {
    /// One line per shown item, numbers included.
    pub items: Vec<String>,
}

impl KnowledgePrompt {
    /// The values that fill the prompt template.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![("items", prompt::section(&self.items))]
    }
}

/// The system and user parts of the knowledge-dream prompt, filled with the shown items,
/// the titles of the projects they point to and the ids of the **window** items — those
/// new or updated in the last 7 days, marked `[new]`: the model
/// stops proposing pairs of two older items when it can see which lines are tonight's news.
pub(super) fn render_prompt(
    items: &[Item],
    project_titles: &BTreeMap<ItemId, String>,
    window: &BTreeSet<ItemId>,
) -> Result<(String, String), EngineError> {
    let parts = KnowledgePrompt {
        items: items
            .iter()
            .enumerate()
            .map(|(index, item)| item_line(index + 1, item, project_titles, window))
            .collect(),
    };
    prompt::render_split(TEMPLATE, &parts.prompt_values(), "dreaming")
}

/// One shown item as a prompt line: `[3] [new] task "Fix the brake light" (project: The car,
/// due 2026-12-10, topics: car, confirmed) — body`, with the `[new]` marker for window items
/// and the markers the model should respect (confirmed, dormant) and a non-default status.
fn item_line(
    number: usize,
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    window: &BTreeSet<ItemId>,
) -> String {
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
    if item.provenance == Provenance::Confirmed {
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
    // The title is cut char-safely to the domain cap (R13), even though stored titles
    // are already validated to it.
    let title: String = item.title.chars().take(MAX_TITLE_CHARS).collect();
    // The `[new]` marker: window items are tonight's news.
    let new = if window.contains(&item.id) {
        " [new]"
    } else {
        ""
    };
    let mut line = format!("[{number}]{new} {} \"{title}\"{attrs}", item.kind);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(BODY_CHARS).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::{item_line, render_prompt};
    use crate::dream::testutil::base_item;
    use jiff::civil::Date;
    use letopis_core::ids::ItemId;
    use letopis_core::item::{ItemKind, ItemStatus, MAX_TITLE_CHARS};
    use std::collections::{BTreeMap, BTreeSet};

    /// The snapshot runs the real prompt code — real [`Item`]s through
    /// [`render_prompt`] — so the project title, due, a non-default status, dormant, the
    /// body cut and the newline flattening are all covered. The window holds only the
    /// decision, so it carries the `[new]` marker and the older project does not.
    #[test]
    fn the_prompt_snapshot() {
        let project_id = ItemId::new();
        let mut project = base_item(ItemKind::Project, "The car");
        project.id = project_id;
        let mut main = base_item(ItemKind::Decision, "Pick the vendor");
        main.status = ItemStatus::Considering;
        main.project = Some(project_id);
        main.due = Some("2026-12-15".parse::<Date>().unwrap());
        main.dormant = true;
        // Over the 150-character body cut, with a newline to flatten.
        main.body = "first line\n".to_string() + &"y".repeat(300);
        let items = vec![main, project];
        let mut titles = BTreeMap::new();
        titles.insert(project_id, "The car".to_string());
        let window: BTreeSet<ItemId> = [items[0].id].into_iter().collect();

        let (system, user) = render_prompt(&items, &titles, &window).unwrap();
        insta::assert_snapshot!(format!("{system}\n---\n{user}"));
    }

    /// The title is cut char-safely to the domain cap in the prompt line.
    #[test]
    fn a_long_title_is_cut_to_the_cap() {
        let item = base_item(ItemKind::Note, &"t".repeat(200));
        let line = item_line(1, &item, &BTreeMap::new(), &BTreeSet::new());
        let quoted = line.split('"').nth(1).unwrap();
        assert_eq!(
            quoted.chars().count(),
            MAX_TITLE_CHARS,
            "the title in the line is cut to {MAX_TITLE_CHARS} characters"
        );
    }

    /// A window item's line carries the `[new]` marker, an
    /// older item's does not.
    #[test]
    fn a_window_item_is_marked_new() {
        let windowed = base_item(ItemKind::Note, "Tonight's news");
        let older = base_item(ItemKind::Note, "Old context");
        let window: BTreeSet<ItemId> = [windowed.id].into_iter().collect();
        let line = item_line(1, &windowed, &BTreeMap::new(), &window);
        assert!(
            line.starts_with("[1] [new] "),
            "the window line is marked: {line}"
        );
        let line = item_line(2, &older, &BTreeMap::new(), &window);
        assert!(
            !line.contains("[new]"),
            "an older item is not marked: {line}"
        );
    }
}
