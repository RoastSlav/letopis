//! The named steps of one context assembly ([`super::assemble_with_hits`]), split out so
//! the assembly stays readable: the KNOWN PEOPLE section ([`people_lines`]) and
//! the known projects ([`project_lines`]). The behaviour is exactly what
//! `assemble_with_hits` ran before the split: same texts, same order of reads, same
//! error values.

use letopis_core::aliases::fold;
use letopis_core::item::Item;
use std::collections::{BTreeMap, BTreeSet};

/// Most aliases of one person shown in KNOWN PEOPLE: the most recently
/// added first. The filing's matching uses every alias; only the prompt is bounded.
const MAX_ALIASES_SHOWN: usize = 4;
/// The KNOWN PEOPLE section's total character budget: people past it are
/// not shown, and the section says it was cut.
const PEOPLE_BUDGET_CHARS: usize = 6000;
/// Most of the other titles a "name shared with" marker lists: the rest are counted,
/// never listed, so one shared name cannot blow the
/// section's character budget.
const MAX_SHARED_SHOWN: usize = 3;

/// The folded keys of a person item: its title and every alias — the
/// keys the KNOWN PEOPLE marking collides on. Structural: the character map only.
fn fold_keys(item: &Item) -> impl Iterator<Item = String> + '_ {
    std::iter::once(fold(&item.title)).chain(item.aliases.iter().map(|alias| fold(alias)))
}

/// The KNOWN PEOPLE section, most recently updated first: each person's title with up
/// to [`MAX_ALIASES_SHOWN`] aliases (most recently added first), a "name shared with"
/// marker when the name folds to somebody else's, and a cut line when the section hits
/// its [`PEOPLE_BUDGET_CHARS`]-character budget. Matching ([`letopis_core::aliases`] and
/// the filing's `Known`) still uses every alias; only what the prompt shows is cut.
pub(super) fn people_lines(people_items: &[Item]) -> Vec<String> {
    // A person's other names ride along, so the model sees "Ivan (also: my
    // brother, Ваньо)" and keeps using the same person instead of making a new one.
    // A person whose name folds to somebody else's (a shared title fold or a
    // shared alias) is marked with the other titles, so the model uses the full name
    // instead of the shared one — the filing itself never picks between them.
    let mut by_fold: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for item in people_items {
        for key in fold_keys(item) {
            by_fold.entry(key).or_default().insert(item.title.clone());
        }
    }
    // The section is bounded — at most [`MAX_ALIASES_SHOWN`] aliases per person
    // (most recently added first; aliases are appended, so the list reads backwards) and
    // [`PEOPLE_BUDGET_CHARS`] characters in total, with a line saying when it was cut.
    // Matching ([`letopis_core::aliases`] and the filing's `Known`) still uses every
    // alias; only what the prompt shows is cut.
    let mut people: Vec<String> = Vec::new();
    let mut budget = PEOPLE_BUDGET_CHARS;
    let mut cut = 0;
    for (index, item) in people_items.iter().enumerate() {
        let shown: Vec<&str> = item
            .aliases
            .iter()
            .rev()
            .take(MAX_ALIASES_SHOWN)
            .map(String::as_str)
            .collect();
        let mut line = if shown.is_empty() {
            item.title.clone()
        } else {
            format!("{} (also: {})", item.title, shown.join(", "))
        };
        let mut others: Vec<String> = Vec::new();
        for key in fold_keys(item) {
            if let Some(titles) = by_fold.get(&key) {
                for title in titles {
                    if *title != item.title && !others.contains(title) {
                        others.push(title.clone());
                    }
                }
            }
        }
        // The shared list is capped — the rest are counted, never
        // listed — so one shared name cannot blow the section's character budget.
        if !others.is_empty() {
            let shown_others: Vec<&str> = others
                .iter()
                .take(MAX_SHARED_SHOWN)
                .map(String::as_str)
                .collect();
            let rest = others.len().saturating_sub(MAX_SHARED_SHOWN);
            let suffix = if rest > 0 {
                format!(" and {rest} more")
            } else {
                String::new()
            };
            line = format!(
                "{line} — name shared with {}{suffix}",
                shown_others.join(", ")
            );
        }
        let cost = line.chars().count() + 1;
        if cut == 0 && !people.is_empty() && budget < cost {
            cut = people_items.len() - index;
            break;
        }
        // Saturating — a line longer than what is left never
        // underflows the budget (and the cap above keeps lines far below it).
        budget = budget.saturating_sub(cost);
        people.push(line);
    }
    if cut > 0 {
        people.push(format!(
            "… {cut} more people not shown: KNOWN PEOPLE hit its {PEOPLE_BUDGET_CHARS}-character budget"
        ));
    }
    people
}

/// The known projects, most recently updated first: the title with the first line of
/// the body, "Title — first line".
pub(super) fn project_lines(project_items: &[Item]) -> Vec<String> {
    project_items
        .iter()
        .map(|item| match item.body.lines().next() {
            Some(first) => format!("{} — {first}", item.title),
            None => item.title.clone(),
        })
        .collect()
}
