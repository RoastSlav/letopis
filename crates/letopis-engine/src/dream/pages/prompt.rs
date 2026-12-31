//! Filling the pages prompts (ARCHITECTURE.md §7): the candidate lines, the page's
//! sections and the item lines, and the rendering of the whole files. Pure: no ports.

use super::{BUILD_TEMPLATE, QUESTION_TEMPLATE, REFRESH_TEMPLATE};
use crate::dream::pages::context::{MAX_SCOPE_ITEMS, item_line};
use crate::error::EngineError;
use crate::prompt;
use letopis_core::item::Item;

/// Most items a candidate line shows: the phrasing prompt
/// needs the shape of the signal, not all of it; the rest are counted. The
/// proposal's lookup uses the cap too: a number above it names an item the
/// model was never shown.
pub(super) const MAX_CANDIDATE_ITEMS: usize = 5;

/// One candidate as the phrasing prompt shows it: the scope in plain words and the
/// items it would cover, numbered — at most [`MAX_CANDIDATE_ITEMS`], the rest counted.
#[must_use]
pub fn candidate_lines(candidates: &[super::context::Candidate]) -> Vec<String> {
    candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let items: Vec<String> = candidate
                .items
                .iter()
                .enumerate()
                .take(MAX_CANDIDATE_ITEMS)
                .map(|(i, item)| item_line(i + 1, item))
                .collect();
            let mut body = items.join("\n");
            if candidate.items.len() > MAX_CANDIDATE_ITEMS {
                body.push_str(&format!(
                    "\n+ {} more items",
                    candidate.items.len() - MAX_CANDIDATE_ITEMS
                ));
            }
            format!(
                "{}. {} ({} items):\n{}",
                index + 1,
                candidate.label,
                candidate.items.len(),
                body
            )
        })
        .collect()
}

/// The scope's item lines, numbered; when the list is cut the
/// last line says so, so the model knows there is more it does not see.
fn item_lines(items: &[Item], cut: bool) -> Vec<String> {
    let mut lines: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(index, item)| item_line(index + 1, item))
        .collect();
    if cut {
        lines.push(format!(
            "(the list is cut to the newest {MAX_SCOPE_ITEMS} items; the rest are not shown)"
        ));
    }
    lines
}

/// The system and user parts of the phrasing prompt.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the template has no system/user separator.
pub fn render_question(
    candidates: &[super::context::Candidate],
) -> Result<(String, String), EngineError> {
    let lines = candidate_lines(candidates);
    let owned: Vec<(&str, String)> = vec![("candidates", prompt::section(&lines))];
    prompt::render_split(QUESTION_TEMPLATE, &owned, "pages")
}

/// The system and user parts of the full-build prompt: the page's question and the
/// whole scope, numbered — or, when `cut`, the newest slice of it with the cut said.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the template has no system/user separator.
pub fn render_build(
    question: &str,
    items: &[Item],
    cut: bool,
) -> Result<(String, String), EngineError> {
    let lines = item_lines(items, cut);
    let owned: Vec<(&str, String)> = vec![
        ("question", question.to_string()),
        ("items", prompt::section(&lines)),
    ];
    prompt::render_split(BUILD_TEMPLATE, &owned, "pages")
}

/// The system and user parts of the refresh prompt: the page's question, its current
/// sections (blocks numbered) and the whole scope, numbered — or, when `cut`, the
/// newest slice of it with the cut said.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the template has no system/user separator.
pub fn render_refresh(
    question: &str,
    sections: &[String],
    items: &[Item],
    cut: bool,
) -> Result<(String, String), EngineError> {
    let lines = item_lines(items, cut);
    let owned: Vec<(&str, String)> = vec![
        ("question", question.to_string()),
        (
            "sections",
            if sections.is_empty() {
                "(the page is empty)".to_string()
            } else {
                sections.join("\n")
            },
        ),
        ("items", prompt::section(&lines)),
    ];
    prompt::render_split(REFRESH_TEMPLATE, &owned, "pages")
}

#[cfg(test)]
mod tests {
    use super::candidate_lines;
    use crate::dream::pages::context::Candidate;
    use letopis_core::ids::ItemId;
    use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};
    use letopis_core::pages::PageScope;

    /// A minimal live item with a distinctive title.
    fn item(title: &str) -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Intention,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Intention.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Stated,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            updated_at: "2026-12-01T10:00:00Z".parse().unwrap(),
        }
    }

    /// The candidate line shows the first items and counts the
    /// rest — the phrasing prompt needs the shape of the signal, not the whole cluster.
    #[test]
    fn the_candidate_line_shows_a_few_items_and_counts_the_rest() {
        let items: Vec<Item> = (0..8).map(|i| item(&format!("item number {i}"))).collect();
        let candidate = Candidate {
            scope: PageScope::WaitingOn {
                value: "money".to_string(),
            },
            items,
            label: "waiting on money".to_string(),
            sensitivity: letopis_core::item::Sensitivity::Normal,
        };
        let lines = candidate_lines(std::slice::from_ref(&candidate));
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(line.contains("waiting on money (8 items)"));
        assert!(line.contains("item number 0"));
        assert!(line.contains("item number 4"));
        assert!(line.contains("+ 3 more items"));
        assert!(!line.contains("item number 5"));
        assert!(!line.contains("item number 7"));
    }
}
