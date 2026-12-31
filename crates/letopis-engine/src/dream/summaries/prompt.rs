//! Filling the project-summary prompt (ARCHITECTURE.md §7): the project's title and
//! current body, its open children and its recently closed ones. Pure: no ports. The
//! model writes plain text only — no ids, no URLs (rule R12).

use super::TEMPLATE;
use crate::dream::summaries::context::ProjectContext;
use crate::error::EngineError;
use crate::prompt;
use letopis_core::item::{Item, MAX_TITLE_CHARS};

/// How much of the project's body goes into the prompt (R13: details/body 2000). The
/// owner's text beyond the cut stays out of the model's sight; the builder keeps it.
const BODY_CHARS: usize = 2000;

/// What the project-summary prompt carries, as plain parts: the project's title and body,
/// and one line per open and per recently closed child. The handler fills these from the
/// project context; a snapshot test can fill them directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SummaryPrompt {
    /// The project's title.
    pub title: String,
    /// The project's current body, cut to `BODY_CHARS` (2000, R13).
    pub body: String,
    /// One line per open child.
    pub open_children: Vec<String>,
    /// One line per child closed in the last 30 days.
    pub closed_children: Vec<String>,
}

impl SummaryPrompt {
    /// The values that fill the prompt template.
    #[must_use]
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        let body = if self.body.trim().is_empty() {
            "(none)".to_string()
        } else {
            self.body.clone()
        };
        vec![
            ("title", self.title.clone()),
            ("body", body),
            ("open_children", prompt::section(&self.open_children)),
            ("closed_children", prompt::section(&self.closed_children)),
        ]
    }
}

/// The system and user parts of the project-summary prompt, filled with the project and
/// its children at the context's strictest sensitivity (the caller pins the request).
pub(super) fn render_prompt(ctx: &ProjectContext) -> Result<(String, String), EngineError> {
    let parts = SummaryPrompt {
        title: ctx.project.title.clone(),
        // The body is cut char-safely to the cap (R13), newlines and all.
        body: ctx.project.body.chars().take(BODY_CHARS).collect(),
        open_children: ctx.open_children.iter().map(child_line).collect(),
        closed_children: ctx.closed_children.iter().map(child_line).collect(),
    };
    prompt::render_split(TEMPLATE, &parts.prompt_values(), "project-summary")
}

/// One child as a prompt line: `- "Order new brakes" (task, open, due 2026-12-15)` —
/// title, status and due. The title is cut char-safely to the domain cap (R13),
/// even though stored titles are already validated to it.
fn child_line(item: &Item) -> String {
    let title: String = item.title.chars().take(MAX_TITLE_CHARS).collect();
    let mut attrs = vec![item.kind.to_string(), item.status.as_str().to_string()];
    if let Some(due) = item.due {
        attrs.push(format!("due {due}"));
    }
    format!("- \"{title}\" ({})", attrs.join(", "))
}

#[cfg(test)]
mod tests {
    use super::{child_line, render_prompt};
    use crate::dream::summaries::context::ProjectContext;
    use crate::dream::testutil::base_item;
    use jiff::civil::Date;
    use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};

    /// The snapshot runs the real prompt code — a real project with a marked old summary
    /// section and real children through [`render_prompt`] — so the title, the body, the
    /// child lines and the empty-section handling are all covered.
    #[test]
    fn the_prompt_snapshot() {
        let mut project = base_item(ItemKind::Project, "The car");
        project.body = concat!(
            "<!-- summary -->\n",
            "The car was at the garage last week.\n",
            "<!-- /summary -->\n",
            "\n",
            "Owner: keep the receipts in the folder."
        )
        .to_string();
        let mut task = base_item(ItemKind::Task, "Order new brakes");
        task.due = Some("2026-12-15".parse::<Date>().unwrap());
        let mut done = base_item(ItemKind::Task, "Fix the brake light");
        done.status = ItemStatus::Done;
        let ctx = ProjectContext {
            project,
            open_children: vec![task],
            closed_children: vec![done],
            sensitivity: Sensitivity::Normal,
        };

        let (system, user) = render_prompt(&ctx).unwrap();
        insta::assert_snapshot!(format!("{system}\n---\n{user}"));
    }

    /// The child line carries the title, kind, status and due.
    #[test]
    fn a_child_line_carries_the_unit_fields() {
        let mut task = base_item(ItemKind::Task, "Order new brakes");
        task.due = Some("2026-12-15".parse::<Date>().unwrap());
        let line = child_line(&task);
        assert_eq!(line, "- \"Order new brakes\" (task, open, due 2026-12-15)");
    }
}
