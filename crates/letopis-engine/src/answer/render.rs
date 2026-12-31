//! The prompt lines the answer context is built from: one numbered item line and the
//! owner's raw message.

use jiff::ZonedDateTime;
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use std::collections::{BTreeMap, HashSet};

use super::images::brings_capture;

/// One numbered line, formatted like the quick pass's lines, plus the item's price and
/// link (they are shown, and the link makes the URL available to `fetch_page`):
/// `[1] task "Call the dentist" (project: Teeth, due 2026-12-10) — body (price: 50 €) url`.
/// A live item that waits on a condition shows `waits on: <condition>` right after the
/// due date. A repeating item also shows its rule and coming occurrence — `repeats yearly,
/// next 2027-03-12` — computed from `zoned`, the question's day in the user's zone. A
/// dormant item shows `dormant since <year-month>`, from its own dates —
/// the marker the prompt's ideas rule asks the model to prefer awake items over. A Thing
/// shows its status and, when known, the date its warranty runs until; a closed item of
/// any kind shows its status, so a recently closed item reads as closed. The body
/// goes in up to `body_cap` characters (a quarter of the budget, so one
/// long item cannot fill everything); the token budget decides how many items fit.
pub(super) fn render_line(
    number: usize,
    item: &Item,
    projects: &BTreeMap<ItemId, String>,
    body_cap: usize,
    zoned: &ZonedDateTime,
    tz: &TimeZone,
) -> String {
    let mut attrs: Vec<String> = Vec::new();
    if let Some(project) = item.project
        && let Some(title) = projects.get(&project)
    {
        attrs.push(format!("project: {title}"));
    }
    if let Some(due) = item.due {
        attrs.push(match item.due_time {
            Some(time) => format!("due {due} {}", crate::receipt::format_time_of_day(time)),
            None => format!("due {due}"),
        });
    }
    // What a live item waits on, right after the due date: the answer must
    // see the condition itself — never a word match on the question (the user's
    // rule), so "what is waiting on money?" finds the item from its own line.
    if item.status.is_live()
        && let Some(condition) = crate::context::waiting_attr(item)
    {
        attrs.push(format!("waits on: {condition}"));
    }
    if let Some(repeat) = item.repeat {
        let mut attr = format!("repeats {}", repeat.rule.phrase());
        if let Some(next) = item.next_occurrence(zoned.date()) {
            attr.push_str(&format!(", next {next}"));
        }
        attrs.push(attr);
    }
    if item.dormant {
        // The dormancy rides on the line itself — since when, from the item's own
        // dates — so the model can prefer awake items for ideas without any question
        // trigger in code (the prompt says it). The marker is when the item was put
        // aside (`dormant_since`), so a later edit does not make an old idea
        // look freshly put aside; rows before the field fall back to the change time.
        let since = item
            .dormant_since
            .unwrap_or(item.updated_at)
            .to_zoned_datetime(tz.clone());
        attrs.push(format!("dormant since {}", since.strftime("%Y-%m")));
    } else {
        let changed = item.updated_at.to_zoned_datetime(tz.clone()).date();
        let created = item.created_at.to_zoned_datetime(tz.clone()).date();
        attrs.push(format!("changed {changed}"));
        if created != changed {
            attrs.push(format!("created {created}"));
        }
    }
    if item.kind == ItemKind::Thing {
        // A Thing is marked with its status — the inventory line says whether
        // the user has it (owned), lent it, or it broke — and with the date its
        // warranty runs until, when known.
        attrs.push(format!("status: {}", item.status.as_str()));
        if let Some(until) = item.warranty_until {
            attrs.push(format!("warranty until {until}"));
        }
    } else if !item.status.is_live() {
        // A closed item of any kind shows its status too: the recently closed
        // items ride in every answer context, and their lines must say
        // they are closed — `[3] task "Change the oil" (status: done)`.
        attrs.push(format!("status: {}", item.status.as_str()));
    }
    if let Some(price) = &item.price {
        attrs.push(format!("price: {price}"));
    }
    attrs.extend(crate::context::numbered::provenance_attr(item).map(str::to_string));
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!(" ({})", attrs.join(", "))
    };
    let mut line = format!("[{number}] {} \"{}\"{attrs}", item.kind, item.title);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(body_cap).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    if let Some(url) = &item.url {
        line.push(' ');
        line.push_str(url);
    }
    line
}

/// Most characters of source document text shown per document in the answer context.
const MAX_DOC_EXCERPT_CHARS: usize = 1_200;
/// Most characters of source document excerpts across the whole answer context.
const MAX_DOC_EXCERPT_TOTAL_CHARS: usize = 2_400;

/// A capped excerpt of attached document text from the item's source captures,
/// or `None` when no unseen source capture carries a document. Each document is
/// excerpted once per answer context (by sha256).
///
/// The rule is per item ([`brings_capture`], fix): a capture this
/// item may not bring stays out of this item's line, even when another item that
/// links it may — a found item sharing a capture with a riding-only one must not
/// put the riding-only one's line over the level. The request's level still comes
/// from [`super::images::showable_images`] over the shown items with the same
/// function, so every capture whose text goes in belongs to a shown item that may
/// bring it, and the request is at least that capture's level.
pub(super) fn document_excerpt(
    item: &Item,
    captures: &BTreeMap<letopis_core::ids::CaptureId, Capture>,
    found: &HashSet<ItemId>,
    base: Sensitivity,
    seen: &mut std::collections::HashSet<String>,
    total: &mut usize,
) -> Option<String> {
    let mut parts = Vec::new();
    for id in &item.captures {
        let Some(capture) = captures.get(id) else {
            continue;
        };
        // This item's own right to the capture: before anything goes into `seen`,
        // so a capture one item may not bring never marks it as shown.
        if !brings_capture(item, capture, found, base) {
            continue;
        }
        for doc in &capture.enrichment.documents {
            let key = if doc.sha256.is_empty() {
                format!("{id}:{}", doc.name.as_deref().unwrap_or("document"))
            } else {
                doc.sha256.clone()
            };
            if !seen.insert(key) {
                continue;
            }
            let text = doc.text.trim();
            if text.is_empty() {
                continue;
            }
            let remaining = MAX_DOC_EXCERPT_TOTAL_CHARS.saturating_sub(*total);
            if remaining == 0 {
                return if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" "))
                };
            }
            let cap = MAX_DOC_EXCERPT_CHARS.min(remaining);
            let name = doc.name.as_deref().unwrap_or("document");
            let cut: String = text.chars().take(cap).collect();
            let cut = cut.replace('\n', " ");
            *total += cut.chars().count();
            parts.push(format!("[source file {name}: {cut}]"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// The user's raw message: the text they sent, transcript included when the capture
/// carries one (voice), never the image notes. Empty when the capture
/// has neither.
pub(super) fn raw_message(capture: &Capture) -> String {
    let typed = capture.input.raw_text.trim();
    match (&capture.enrichment.transcript, typed) {
        (Some(transcript), "") => transcript.trim().to_string(),
        (Some(transcript), typed) => format!("{typed}\n{}", transcript.trim()),
        (None, typed) => typed.to_string(),
    }
}

/// Whether the question names this person or project: every word of the title (two
/// letters or more) appears as a whole word in the question.
pub(super) fn names(title: &str, question: &str) -> bool {
    let words: HashSet<String> = question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 2)
        .map(|word| word.to_lowercase())
        .collect();
    let title_words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 2)
        .map(|word| word.to_lowercase())
        .collect();
    !title_words.is_empty() && title_words.iter().all(|word| words.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::{ItemStatus, Provenance};

    #[test]
    fn the_answer_line_marks_provenance() {
        let now: jiff::Timestamp = "2026-12-09T08:00:00Z".parse().unwrap();
        let tz = TimeZone::UTC;
        crate::context::numbered::provenance_tests::assert_marks(|item| {
            render_line(
                1,
                item,
                &BTreeMap::new(),
                200,
                &now.to_zoned_datetime(tz.clone()),
                &tz,
            )
        });
    }

    /// A dormant item's line shows `dormant since <year-month>`, and the marker is
    /// when the item was put aside — `dormant_since` — not the last change:
    /// a March put-aside on an item updated in June still says March, and a row
    /// without the field falls back to the change time.
    #[test]
    fn the_answer_line_marks_when_the_item_was_put_aside() {
        let now: jiff::Timestamp = "2026-12-09T08:00:00Z".parse().unwrap();
        let tz = TimeZone::UTC;
        let mut item = crate::context::numbered::provenance_tests::item_with(Provenance::Stated);
        item.kind = ItemKind::Intention;
        item.dormant = true;
        item.dormant_since = Some("2026-03-15T09:00:00Z".parse().unwrap());
        item.updated_at = "2026-06-20T09:00:00Z".parse().unwrap();
        let line = render_line(
            1,
            &item,
            &BTreeMap::new(),
            200,
            &now.to_zoned_datetime(tz.clone()),
            &tz,
        );
        assert!(
            line.contains("dormant since 2026-03"),
            "the marker is the put-aside month: {line}"
        );
        assert!(
            !line.contains("2026-06"),
            "the later change does not move the marker: {line}"
        );
        item.dormant_since = None;
        let line = render_line(
            1,
            &item,
            &BTreeMap::new(),
            200,
            &now.to_zoned_datetime(tz.clone()),
            &tz,
        );
        assert!(
            line.contains("dormant since 2026-06"),
            "a row without the field falls back to the change time: {line}"
        );
    }

    /// A live item's line shows what it waits on right after the due date; a closed
    /// item and a blank condition show nothing, newlines become spaces, and the
    /// condition is cut to 200 characters.
    #[test]
    fn the_answer_line_shows_what_the_item_waits_on() {
        let now: jiff::Timestamp = "2026-12-09T08:00:00Z".parse().unwrap();
        let tz = TimeZone::UTC;
        let render = |item: &Item| {
            render_line(
                1,
                item,
                &BTreeMap::new(),
                200,
                &now.to_zoned_datetime(tz.clone()),
                &tz,
            )
        };
        let mut item = crate::context::numbered::provenance_tests::item_with(Provenance::Stated);
        item.kind = ItemKind::Task;
        item.status = ItemKind::Task.default_status();
        item.title = "New lens".into();
        item.due = Some("2026-12-10".parse().unwrap());
        item.waiting_on = Some("money / bonus\nnext quarter".into());
        assert!(
            render(&item).contains("due 2026-12-10, waits on: money / bonus next quarter"),
            "the condition follows the due date: {}",
            render(&item)
        );
        item.status = ItemStatus::Dropped;
        assert!(
            !render(&item).contains("waits on"),
            "a closed item shows no wait: {}",
            render(&item)
        );
        item.status = ItemKind::Task.default_status();
        item.waiting_on = Some("   ".into());
        assert!(
            !render(&item).contains("waits on"),
            "a blank condition shows nothing: {}",
            render(&item)
        );
        item.waiting_on = Some("x".repeat(250));
        let line = render(&item);
        assert!(
            line.contains(&format!("waits on: {}", "x".repeat(200))),
            "the condition is cut to 200 characters: {line}"
        );
        assert!(
            !line.contains("x".repeat(201).as_str()),
            "the cut holds: {line}"
        );
    }
}
