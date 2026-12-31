//! The existing Person and Project items, indexed so names resolve without asking the
//! store twice: a person matches by their folded title **or** any of their
//! folded aliases, so "Иван", "IVAN" and an alias of "Ivan" all find the same Person
//! item instead of splitting the facts across four people. The fold is the character
//! map in [`letopis_core::aliases::fold`] — structural, never a word list.
//!
//! A name that folds to several people is **ambiguous**: the index keeps every
//! candidate, [`Known::person`] says so, and no caller ever picks one — the fact is
//! kept without a person link and the receipt asks the user which one they meant.

use letopis_core::{
    aliases::fold,
    item::{Item, ItemKind},
};
use std::collections::BTreeMap;

/// What a name resolves to among the known people.
#[derive(Debug)]
pub enum PersonMatch<'a> {
    /// Exactly one person carries the name, by title or alias.
    One(&'a Item),
    /// Several people carry the name: never pick one, never make a new person for it —
    /// the fact is kept without a person link and the receipt names the candidates so
    /// the user can say which one in conversation.
    Ambiguous(Vec<&'a Item>),
    /// Nobody carries the name.
    None,
}

impl<'a> PersonMatch<'a> {
    /// The person when exactly one carries the name, `None` when ambiguous or unknown.
    #[must_use]
    pub fn one(self) -> Option<&'a Item> {
        match self {
            Self::One(item) => Some(item),
            _ => None,
        }
    }

    /// The candidates when the name is ambiguous, else an empty list.
    #[must_use]
    pub fn candidates(self) -> Vec<&'a Item> {
        match self {
            Self::Ambiguous(candidates) => candidates,
            _ => Vec::new(),
        }
    }
}

/// The existing Person and Project items, by folded title — people also by their folded
/// aliases — so names resolve without asking the store twice. Every person whose fold
/// key collides with another person's stays a candidate: `person()` reports the
/// collision instead of picking by store order.
#[derive(Debug, Default)]
pub struct Known {
    /// `fold(title)` → every Person item with that folded title.
    people: BTreeMap<String, Vec<Item>>,
    /// `fold(alias)` → every Person item carrying that folded alias.
    aliases: BTreeMap<String, Vec<Item>>,
    /// `title.to_lowercase()` → the Project item.
    projects: BTreeMap<String, Item>,
}

impl Known {
    /// Indexes the Person and Project items by their folded titles, and each Person's
    /// aliases too; other kinds are ignored. Colliding keys keep every candidate.
    pub fn new(items: impl IntoIterator<Item = Item>) -> Self {
        let mut known = Self::default();
        for item in items {
            match item.kind {
                ItemKind::Person => {
                    known
                        .people
                        .entry(fold(&item.title))
                        .or_default()
                        .push(item.clone());
                    for alias in &item.aliases {
                        known
                            .aliases
                            .entry(fold(alias))
                            .or_default()
                            .push(item.clone());
                    }
                }
                ItemKind::Project => {
                    known
                        .projects
                        .entry(item.title.to_lowercase())
                        .or_insert_with(|| item.clone());
                }
                _ => {}
            }
        }
        known
    }

    /// The Person item named `name`: matched against the folded titles first, then the
    /// folded aliases. Exactly one title match wins over any alias; several
    /// people under one fold key — titles or aliases — come back [`PersonMatch::Ambiguous`]
    /// with every candidate, never an arbitrary one.
    pub fn person(&self, name: &str) -> PersonMatch<'_> {
        let key = fold(name);
        let titles: &[Item] = self.people.get(&key).map_or(&[], Vec::as_slice);
        // A single title match wins over aliases; several title matches stay ambiguous
        // among themselves; only zero title matches fall through to the aliases.
        let candidates: &[Item] = if titles.len() == 1 {
            titles
        } else if titles.is_empty() {
            self.aliases.get(&key).map_or(&[], Vec::as_slice)
        } else {
            titles
        };
        match candidates.len() {
            0 => PersonMatch::None,
            1 => PersonMatch::One(&candidates[0]),
            _ => PersonMatch::Ambiguous(candidates.iter().collect()),
        }
    }

    /// The Project item named `name`, matched case-insensitively.
    pub fn project(&self, name: &str) -> Option<&Item> {
        self.projects.get(&name.to_lowercase())
    }
}

/// The receipt line for a name that resolves to several people: it starts with the
/// name the user used, and shows each candidate by what
/// tells it apart — the title plus the person's other aliases, never the shared one.
pub(super) fn ambiguous_line(name: &str, candidates: &[&Item]) -> String {
    let shared = fold(name);
    let names: Vec<String> = candidates
        .iter()
        .map(|item| {
            let others: Vec<&str> = item
                .aliases
                .iter()
                .map(String::as_str)
                .filter(|alias| fold(alias) != shared)
                .collect();
            if others.is_empty() {
                item.title.clone()
            } else {
                format!("{} (also: {})", item.title, others.join(", "))
            }
        })
        .collect();
    format!(
        "Not sure which '{name}': {} — tell me and I'll fix it",
        names.join(" or ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::{ItemStatus, Origin, Provenance, Sensitivity};

    /// A Person item titled `title` with `aliases`, for the matching tests.
    fn person(title: &str, aliases: &[&str]) -> Item {
        Item {
            id: letopis_core::ids::ItemId::new(),
            kind: ItemKind::Person,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemStatus::Open,
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Extracted,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-09T08:00:00Z".parse().unwrap(),
            updated_at: "2026-12-09T08:00:00Z".parse().unwrap(),
        }
    }

    /// The title of the one person a match found, for the assertions below.
    fn one_title(known_match: PersonMatch<'_>) -> Option<String> {
        known_match.one().map(|item| item.title.clone())
    }

    /// "Иван" matches "Ivan", "IVAN" matches "ivan" — the fold makes
    /// script and case irrelevant.
    #[test]
    fn titles_match_across_script_and_case() {
        let known = Known::new([person("Ivan", &[])]);
        for name in ["Иван", "IVAN", "ivan", "Ivan"] {
            assert_eq!(
                one_title(known.person(name)),
                Some("Ivan".to_string()),
                "{name:?} must match"
            );
        }
        assert!(matches!(known.person("Maria"), PersonMatch::None));
    }

    /// An alias matches: "my brother" and "Ваньо" resolve through the alias index.
    #[test]
    fn aliases_match_too() {
        let known = Known::new([person("Ivan", &["my brother", "Ваньо"])]);
        assert_eq!(
            one_title(known.person("My Brother")),
            Some("Ivan".to_string())
        );
        assert_eq!(one_title(known.person("Ваньо")), Some("Ivan".to_string()));
        assert_eq!(one_title(known.person("VANYO")), Some("Ivan".to_string()));
    }

    /// "щ" folds to "sht", so "Щерьо" matches "Shteryo".
    #[test]
    fn sht_matches_across_scripts() {
        let known = Known::new([person("Shteryo", &[])]);
        assert_eq!(
            one_title(known.person("Щерьо")),
            Some("Shteryo".to_string())
        );
    }

    /// A title match wins over an alias match: when "Ваньо" is Ivan's alias but also
    /// the folded title of another person, the other person wins.
    #[test]
    fn a_title_wins_over_an_alias() {
        let ivan = person("Ivan", &["Ваньо"]);
        let vanyo = person("Vanyo", &[]);
        let known = Known::new([ivan, vanyo]);
        // fold("Ваньо") = fold("Vanyo") = "vanyo": the title is found first.
        assert_eq!(one_title(known.person("Ваньо")), Some("Vanyo".to_string()));
        // A name that is nobody's title still resolves through an alias.
        let known = Known::new([person("Ivan", &["my brother"])]);
        assert_eq!(
            one_title(known.person("my brother")),
            Some("Ivan".to_string())
        );
    }

    /// Two people carrying the same alias are ambiguous — every candidate comes
    /// back, never an arbitrary one. The receipt line starts with the name the user
    /// used and shows each candidate by its other aliases, never the shared one.
    #[test]
    fn a_shared_alias_is_ambiguous() {
        let ivan = person("Ivan", &["my brother", "Ваньо"]);
        let petrov = person("Ivan Petrov", &["my brother"]);
        let known = Known::new([ivan, petrov]);
        let PersonMatch::Ambiguous(candidates) = known.person("my brother") else {
            panic!("a shared alias must be ambiguous");
        };
        let titles: Vec<&str> = candidates.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, vec!["Ivan", "Ivan Petrov"]);
        let line = ambiguous_line("my brother", &candidates);
        assert_eq!(
            line,
            "Not sure which 'my brother': Ivan (also: Ваньо) or Ivan Petrov — tell me and I'll fix it"
        );
    }

    /// Two titles that fold together ("Ivan" and "Иван") are ambiguous too.
    #[test]
    fn folded_title_collisions_are_ambiguous() {
        let known = Known::new([person("Ivan", &[]), person("Иван", &[])]);
        let PersonMatch::Ambiguous(candidates) = known.person("ivan") else {
            panic!("colliding titles must be ambiguous");
        };
        assert_eq!(candidates.len(), 2);
    }

    /// A single title match is still exactly one person even when an alias of
    /// the same fold belongs to somebody else.
    #[test]
    fn one_title_beats_a_colliding_alias() {
        let ivan = person("Ivan", &[]);
        let other = person("Other", &["Иван"]);
        let known = Known::new([ivan, other]);
        // "Иван" folds to "ivan": Ivan's title wins; Other's alias does not compete.
        assert_eq!(one_title(known.person("Иван")), Some("Ivan".to_string()));
    }

    /// Projects keep their case-insensitive title match.
    #[test]
    fn projects_match_by_title() {
        let mut project = person("The car", &[]);
        project.kind = ItemKind::Project;
        let known = Known::new([project]);
        assert!(known.project("THE CAR").is_some());
        assert!(known.project("The Cars").is_none());
    }
}
