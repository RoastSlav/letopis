//! The text each tool answers with: short, numbered or dated lines, never a JSON dump.

use letopis_core::capture::CaptureStatus;
use letopis_core::item::Item;
use letopis_engine::api_reads::{Agenda, AgendaEntry, CaptureView, ItemDetail};

/// `1. <line> (id: <uuid>)` per hit, or a plain "nothing" line.
pub(crate) fn search(found: &[(Item, String)]) -> String {
    if found.is_empty() {
        return "nothing stored matches".into();
    }
    found
        .iter()
        .enumerate()
        .map(|(i, (item, line))| format!("{}. {line} (id: {})", i + 1, item.id))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The item's line, its body in full, then its project and topics.
pub(crate) fn item(detail: &ItemDetail) -> String {
    let mut parts = vec![format!("{} (id: {})", detail.line, detail.item.id)];
    if !detail.item.body.trim().is_empty() {
        parts.push(detail.item.body.clone());
    }
    let mut facts = Vec::new();
    if let Some((id, title)) = &detail.project {
        facts.push(format!("Project: {title} (id: {id})"));
    }
    if !detail.item.topics.is_empty() {
        let topics: Vec<String> = detail.item.topics.iter().map(ToString::to_string).collect();
        facts.push(format!("Topics: {}", topics.join(", ")));
    }
    if !facts.is_empty() {
        parts.push(facts.join("\n"));
    }
    parts.join("\n\n")
}

fn entry(entry: &AgendaEntry) -> String {
    format!("- {}: {} (id: {})", entry.date, entry.line, entry.item.id)
}

/// Overdue tasks under their own heading first, then the dated lines of the window.
pub(crate) fn upcoming(agenda: &Agenda) -> String {
    if agenda.upcoming.is_empty() && agenda.overdue.is_empty() {
        return format!("Today is {}. Nothing is coming up.", agenda.today);
    }
    let mut parts = vec![format!("Today is {}.", agenda.today)];
    if !agenda.overdue.is_empty() {
        let lines: Vec<String> = agenda.overdue.iter().map(entry).collect();
        parts.push(format!("Overdue:\n{}", lines.join("\n")));
    }
    if !agenda.upcoming.is_empty() {
        let lines: Vec<String> = agenda.upcoming.iter().map(entry).collect();
        parts.push(format!("Upcoming:\n{}", lines.join("\n")));
    }
    parts.join("\n\n")
}

/// The word for a capture's status, as the JSON API spells it.
fn status_word(status: CaptureStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// A capture's status, its last error, and the lines of the items it filed.
pub(crate) fn capture(view: &CaptureView) -> String {
    let mut parts = vec![format!("status: {}", status_word(view.status))];
    if let Some(error) = &view.error {
        parts.push(format!("error: {error}"));
    }
    if view.items.is_empty() {
        parts.push("filed: nothing yet".into());
    } else {
        let lines: Vec<String> = view
            .items
            .iter()
            .map(|(id, line)| format!("- {line} (id: {id})"))
            .collect();
        parts.push(format!("filed:\n{}", lines.join("\n")));
    }
    parts.join("\n")
}
