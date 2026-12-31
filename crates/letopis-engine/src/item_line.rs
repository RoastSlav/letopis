//! One item as one line of text, the form `look_up` and the API's recall share:
//! `task "Call the dentist" (project: Teeth, due 2026-12-10, changed 2026-11-03, inferred) — body`.

use crate::context::numbered::provenance_attr;
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use std::collections::BTreeMap;

/// How much of an item's body goes into its line.
pub const BODY_CHARS: usize = 150;

/// The titles of the projects the items point to, for their lines.
///
/// # Errors
///
/// [`EngineError::Store`] when the projects cannot be read.
pub async fn project_titles(
    deps: &Deps,
    items: &[Item],
) -> Result<BTreeMap<ItemId, String>, EngineError> {
    crate::context::numbered::project_titles(deps, items).await
}

/// One item's line, without a number: kind and title, the status of a closed item
/// (`[done]`, `[dropped]`), then in brackets the project, due date, what a live item
/// waits on, the dates it was changed and created (created only when it differs), price
/// and provenance, then the body cut to [`BODY_CHARS`]. Dates are in the zone `tz`.
#[must_use]
pub fn item_line(
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    tz: &jiff::tz::TimeZone,
) -> String {
    item_line_with_first_mark(item, projects, tz, None)
}

/// One item's line as [`item_line`], with `first_mark` as the first of its marks — the
/// changed list of `look_up` puts `added`/`changed` there. `None`
/// gives the plain line every other caller gets.
#[must_use]
pub fn item_line_with_first_mark(
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    tz: &jiff::tz::TimeZone,
    first_mark: Option<&str>,
) -> String {
    let mut attrs: Vec<String> = Vec::new();
    if let Some(mark) = first_mark {
        attrs.push(mark.to_string());
    }
    if let Some(project) = item.project
        && let Some(title) = projects.get(&project)
    {
        attrs.push(format!("project: {title}"));
    }
    if let Some(due) = item.due {
        attrs.push(format!("due {due}"));
    }
    // What a live item waits on, right after the due date — the same attribute
    // the answer's line shows, so `look_up` and the API's recall carry it too.
    if item.status.is_live()
        && let Some(condition) = crate::context::waiting_attr(item)
    {
        attrs.push(format!("waits on: {condition}"));
    }
    let changed = item.updated_at.to_zoned_datetime(tz.clone()).date();
    let created = item.created_at.to_zoned_datetime(tz.clone()).date();
    attrs.push(format!("changed {changed}"));
    if created != changed {
        attrs.push(format!("created {created}"));
    }
    if let Some(price) = &item.price {
        attrs.push(format!("price: {price}"));
    }
    attrs.extend(provenance_attr(item).map(str::to_string));
    let attrs = format!(" ({})", attrs.join(", "));
    let status = if item.status.is_live() {
        String::new()
    } else {
        format!(" [{}]", item.status.as_str())
    };
    let mut line = format!("{} \"{}\"{status}{attrs}", item.kind, item.title);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(BODY_CHARS).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::numbered::provenance_tests::item_with;
    use letopis_core::item::{ItemKind, ItemStatus, Provenance};

    /// Pins one line: project, due, changed and created dates, price, inferred, body cut.
    #[test]
    fn one_line_has_every_part() {
        let mut item = item_with(Provenance::Inferred);
        item.kind = ItemKind::Task;
        item.status = ItemKind::Task.default_status();
        item.title = "Call the dentist".into();
        item.body = format!("line one\n{}", "x".repeat(200));
        item.due = Some("2026-12-10".parse().unwrap());
        item.price = Some("50 EUR".into());
        item.created_at = "2026-11-03T08:00:00Z".parse().unwrap();
        let project = ItemId::new();
        item.project = Some(project);
        let projects = BTreeMap::from([(project, "Teeth".to_string())]);
        let line = item_line(&item, &projects, &jiff::tz::TimeZone::UTC);
        let body = format!("line one {}", "x".repeat(BODY_CHARS - 9));
        assert_eq!(
            line,
            format!(
                "task \"Call the dentist\" (project: Teeth, due 2026-12-10, changed 2026-12-09, created 2026-11-03, price: 50 EUR, inferred) — {body}"
            )
        );
    }

    /// A live item's line shows what it waits on right after the due date; a closed
    /// item shows none, and newlines in the condition become spaces.
    #[test]
    fn the_line_shows_what_the_item_waits_on() {
        let mut item = item_with(Provenance::Stated);
        item.kind = ItemKind::Task;
        item.status = ItemKind::Task.default_status();
        item.title = "New lens".into();
        item.due = Some("2026-12-10".parse().unwrap());
        item.waiting_on = Some("money\nbonus".into());
        let line = item_line(&item, &BTreeMap::new(), &jiff::tz::TimeZone::UTC);
        assert!(
            line.contains("due 2026-12-10, waits on: money bonus"),
            "the condition follows the due date: {line}"
        );
        item.status = ItemStatus::Dropped;
        let closed = item_line(&item, &BTreeMap::new(), &jiff::tz::TimeZone::UTC);
        assert!(
            !closed.contains("waits on"),
            "a closed item shows no wait: {closed}"
        );
    }

    /// The changed list's mark is the first of the line's marks, on a live item and on a
    /// closed one alike: the brackets open with it, before the due
    /// date and the other dates.
    #[test]
    fn the_first_mark_comes_first_on_a_live_and_on_a_closed_line() {
        let mut item = item_with(Provenance::Stated);
        item.kind = ItemKind::Task;
        item.status = ItemKind::Task.default_status();
        item.title = "Call the dentist".into();
        item.due = Some("2026-12-10".parse().unwrap());
        let live = item_line_with_first_mark(
            &item,
            &BTreeMap::new(),
            &jiff::tz::TimeZone::UTC,
            Some("added"),
        );
        assert!(
            live.contains("\"Call the dentist\" (added, due 2026-12-10, changed "),
            "the mark opens the live line's brackets, before the due date: {live}"
        );
        item.status = ItemStatus::Done;
        let closed = item_line_with_first_mark(
            &item,
            &BTreeMap::new(),
            &jiff::tz::TimeZone::UTC,
            Some("changed"),
        );
        assert!(
            closed.contains("\"Call the dentist\" [done] (changed, due 2026-12-10, changed "),
            "the mark opens the closed line's brackets too: {closed}"
        );
        assert_eq!(
            item_line(&item, &BTreeMap::new(), &jiff::tz::TimeZone::UTC),
            closed.replace(
                "(changed, due 2026-12-10, changed ",
                "(due 2026-12-10, changed "
            ),
            "the plain line has no mark"
        );
    }
}
