//! Rules that flag likely duplicates before the model looks: cheap and
//! pure, no model call. The check step shows the reasons to the checker, which decides;
//! items are named by their numbers in the check prompt (rule R12), so this module works
//! on positions, never ids in text.

use letopis_core::item::Item;

/// The title as a comparison key: lowercase, punctuation dropped, whitespace collapsed
/// to single spaces.
#[must_use]
pub fn title_key(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut space = false;
    for c in t.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
            space = false;
        } else if !space && !out.is_empty() {
            out.push(' ');
            space = true;
        }
    }
    out.trim().to_string()
}

/// The number of words in a [`title_key`] output.
fn word_count(key: &str) -> usize {
    if key.is_empty() {
        0
    } else {
        key.split(' ').count()
    }
}

/// Whether two titles are near-identical: the keys are equal, or one key contains the
/// other and both have 3 or more words.
#[must_use]
pub fn near_same(a: &str, b: &str) -> bool {
    let (ka, kb) = (title_key(a), title_key(b));
    if ka == kb {
        return true;
    }
    let contained = ka.contains(&kb) || kb.contains(&ka);
    contained && word_count(&ka) >= 3 && word_count(&kb) >= 3
}

/// Whether two items could have come from the same message: they share a capture.
fn same_message(a: &Item, b: &Item) -> bool {
    a.captures
        .iter()
        .any(|capture| b.captures.contains(capture))
}

/// The reason two items are suspects, by their numbers in the check prompt: the changed
/// items are `[1]`–`[k]`, the stored ones `[k+1]`…, so in the concatenated list an item's
/// number is its position plus one. `None` when they are not suspects.
fn reason(na: usize, nb: usize, a: &Item, b: &Item) -> Option<String> {
    if !a.status.is_live() || !b.status.is_live() || a.kind != b.kind {
        return None;
    }
    if title_key(&a.title) == title_key(&b.title) && same_message(a, b) {
        return Some(format!(
            "[{na}] and [{nb}] are both {} \"{}\" filed from the same message",
            a.kind, a.title
        ));
    }
    if a.project == b.project && near_same(&a.title, &b.title) {
        return Some(format!(
            "[{na}] and [{nb}] are both live {} \"{}\" that look like the same thing",
            a.kind, a.title
        ));
    }
    None
}

/// The duplicate suspicions among the items the check prompt will show: `changed` are
/// the items the filing touched (numbers `[1]`–`[k]`), `others` the related stored items
/// (`[k+1]`…). Each returned string is one reason, naming the items by those numbers.
#[must_use]
pub fn suspects(changed: &[Item], others: &[Item]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let all: Vec<&Item> = changed.iter().chain(others).collect();
    for (ia, a) in all.iter().enumerate() {
        for (ib, b) in all.iter().enumerate().skip(ia + 1) {
            if let Some(reason) = reason(ia + 1, ib + 1, a, b)
                && !found.contains(&reason)
            {
                found.push(reason);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ids::{CaptureId, ItemId};
    use letopis_core::item::{ItemKind, ItemStatus, Provenance};

    /// A minimal item for the rule tests: kind, title, project, status and captures.
    fn item(
        kind: ItemKind,
        title: &str,
        project: Option<ItemId>,
        status: ItemStatus,
        captures: Vec<CaptureId>,
    ) -> Item {
        Item {
            id: ItemId::new(),
            kind,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status,
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Extracted,
            origin: letopis_core::item::Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: letopis_core::item::Sensitivity::Normal,
            captures,
            created_at: jiff::Timestamp::UNIX_EPOCH,
            updated_at: jiff::Timestamp::UNIX_EPOCH,
        }
    }

    #[test]
    fn title_key_normalizes() {
        assert_eq!(title_key("Call the  Dentist!"), "call the dentist");
        assert_eq!(title_key("  LG, G3 — server  "), "lg g3 server");
    }

    #[test]
    fn near_same_needs_equal_keys_or_containment_with_words() {
        assert!(near_same("Call the dentist", "call THE dentist!"));
        // Containment counts only when both sides have 3 or more words.
        assert!(near_same("call the dentist", "call the dentist in sofia"));
        assert!(!near_same("call ivan", "call ivan about the bike"));
        assert!(!near_same("bike", "bicycle"));
    }

    #[test]
    fn same_kind_and_project_near_titles_are_flagged() {
        let project = ItemId::new();
        let a = item(
            ItemKind::Task,
            "Fix the brake light",
            Some(project),
            ItemStatus::Open,
            vec![],
        );
        let b = item(
            ItemKind::Task,
            "fix the brake lights",
            Some(project),
            ItemStatus::Open,
            vec![],
        );
        let found = suspects(&[], &[a, b]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("[1]") && found[0].contains("[2]"),
            "{}",
            found[0]
        );
    }

    #[test]
    fn different_kinds_or_projects_or_dead_items_are_not_flagged() {
        let project = ItemId::new();
        let task = item(
            ItemKind::Task,
            "Fix the brake light",
            Some(project),
            ItemStatus::Open,
            vec![],
        );
        let note = item(
            ItemKind::Note,
            "Fix the brake light",
            Some(project),
            ItemStatus::Open,
            vec![],
        );
        assert!(
            suspects(&[], &[task.clone(), note]).is_empty(),
            "different kinds"
        );
        let other_project = item(
            ItemKind::Task,
            "Fix the brake light",
            Some(ItemId::new()),
            ItemStatus::Open,
            vec![],
        );
        assert!(
            suspects(&[], &[task.clone(), other_project]).is_empty(),
            "different projects"
        );
        let done = item(
            ItemKind::Task,
            "Fix the brake light",
            Some(project),
            ItemStatus::Done,
            vec![],
        );
        assert!(
            suspects(&[], &[task, done]).is_empty(),
            "a closed item is not live"
        );
    }

    #[test]
    fn same_message_same_kind_and_title_is_flagged() {
        let capture = CaptureId::new();
        let a = item(
            ItemKind::Task,
            "Order a new pump",
            None,
            ItemStatus::Open,
            vec![capture],
        );
        let b = item(
            ItemKind::Task,
            "order a NEW pump",
            None,
            ItemStatus::Open,
            vec![capture],
        );
        let found = suspects(std::slice::from_ref(&a), &[b]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("same message"), "{}", found[0]);
        // Different messages and a different title: no reason at all.
        let c = item(
            ItemKind::Task,
            "Order a used pump",
            None,
            ItemStatus::Open,
            vec![CaptureId::new()],
        );
        assert!(suspects(std::slice::from_ref(&a), &[c]).is_empty());
    }
}
