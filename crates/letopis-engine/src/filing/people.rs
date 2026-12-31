//! Step 1 of the filing translation: people and projects first, so items can refer to
//! them with `ItemRef::New(i)`. An existing person's facts become lines added to their
//! body; a new person's facts are the body. A project's summary is the body of a new
//! project, or replaces a known one's. Aliases: a known person's new names ride
//! as a logged update; a new person's names ride on the create.

use super::build::Builder;
use super::json::FilingJson;
use super::known::{PersonMatch, ambiguous_line};
use super::{BODY_CAP, FACT_CAP, FilingError, Known, Summary, TITLE_CAP, body_has_line, text};
use letopis_core::aliases::{fold, normalize};
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::item::{Item, ItemKind, Sensitivity};
use std::collections::BTreeSet;

/// Step 1: people and projects first, so items can refer to them with `ItemRef::New(i)`.
pub(super) fn people_and_projects(
    json: &FilingJson,
    b: &mut Builder,
    summary: &mut Summary,
    known: &Known,
) -> Result<(), FilingError> {
    for person in &json.people {
        let name = crate::text::cut(person.name.trim(), TITLE_CAP);
        if name.is_empty() {
            return Err(FilingError::Invalid("a person has no name".into()));
        }
        b.note_person(&name);
        match known.person(&name) {
            PersonMatch::One(item) => {
                let new_facts: Vec<String> = super::trimmed(&person.facts)
                    .map(|fact| crate::text::cut(fact, FACT_CAP))
                    .filter(|fact| !body_has_line(&item.body, fact))
                    .collect();
                // The other names for this person, merged with the ones they
                // carry — nothing new means no update, and a name another person already
                // carries is skipped, not added.
                let (aliases, skipped) = merged_aliases(known, item, &person.aliases);
                note_skipped(b, &item.title, &skipped);
                let mut patch = ItemPatch::default();
                let flagged = person.sensitive && item.sensitivity != Sensitivity::Sensitive;
                if new_facts.is_empty() && aliases == item.aliases && !flagged {
                    continue;
                }
                if !new_facts.is_empty() {
                    let mut body = item.body.clone();
                    for fact in &new_facts {
                        if !body.is_empty() {
                            body.push('\n');
                        }
                        body.push_str(fact);
                    }
                    patch.body = Some(body);
                }
                if aliases != item.aliases {
                    patch.aliases = Some(aliases);
                }
                let changes = !patch.is_empty();
                b.raise_stored(&mut patch, item, person.sensitive, changes);
                let reason = match (patch.body.is_some(), patch.aliases.is_some()) {
                    (true, true) => format!("new facts and names about {name} from the message"),
                    (true, false) => format!("new facts about {name} from the message"),
                    (false, true) => format!("new names for {name} from the message"),
                    (false, false) => {
                        format!("the message makes what it says about {name} sensitive")
                    }
                };
                b.push(ChangeOp::Update {
                    id: item.id,
                    patch,
                    reason,
                });
                // The summary names the person's title, not the alias the message
                // used — "updated Ivan", even when the message said "my brother".
                summary.updated.push(item.title.clone());
            }
            // The name belongs to several people — never pick one and never make
            // a new person for it; the receipt names the candidates so the user says
            // which one they meant. The facts are still kept — as
            // notes linked to nobody, logged and undoable like any filing — until the
            // owner says which person they meant; nothing is dropped for the confusion.
            PersonMatch::Ambiguous(candidates) => {
                b.warn_once(ambiguous_line(&name, &candidates));
                for fact in super::trimmed(&person.facts) {
                    let fact = crate::text::cut(fact, FACT_CAP);
                    let title = crate::text::cut(&fact, TITLE_CAP);
                    let mut draft = b.draft_for(ItemKind::Note, &title);
                    b.mark_draft(&mut draft, person.sensitive);
                    draft.body = fact;
                    b.push(ChangeOp::Create {
                        draft,
                        reason: format!(
                            "a fact about {name}, kept unlinked until the owner says which person they meant"
                        ),
                    });
                    b.created.push((ItemKind::Note, title));
                }
            }
            PersonMatch::None => {
                let body = super::trimmed(&person.facts)
                    .map(|fact| crate::text::cut(fact, FACT_CAP))
                    .collect::<Vec<_>>()
                    .join("\n");
                // The other names this message uses for the new person; a name
                // that is the person's own title is not an alias, and one another person
                // already carries is skipped, not added.
                let (aliases, skipped) = new_aliases(known, &name, &person.aliases);
                note_skipped(b, &name, &skipped);
                let made = b.create_or_ref(
                    ItemKind::Person,
                    &name,
                    body,
                    "a new person from the message",
                    &aliases,
                );
                b.raise_new(made, person.sensitive);
            }
        }
    }

    for project in &json.projects {
        let name = crate::text::cut(project.name.trim(), TITLE_CAP);
        if name.is_empty() {
            return Err(FilingError::Invalid("a project has no name".into()));
        }
        let summary_text = text(project.summary.as_deref()).map(|s| crate::text::cut(&s, BODY_CAP));
        match known.project(&name) {
            Some(item) => {
                if let Some(text) = summary_text.filter(|text| *text != item.body) {
                    let mut patch = ItemPatch {
                        body: Some(text),
                        ..ItemPatch::default()
                    };
                    // The message's words about the project raise it like every other
                    // stored item: a `Sensitive` capture changing it (fix).
                    // A project entry carries no sensitivity flag of its own, so the
                    // capture's level is the only raiser here.
                    let changes = !patch.is_empty();
                    b.raise_stored(&mut patch, item, false, changes);
                    b.push(ChangeOp::Update {
                        id: item.id,
                        patch,
                        reason: "the message changes what the project is".into(),
                    });
                    summary.updated.push(name.to_string());
                }
            }
            None => {
                let body = summary_text.unwrap_or_default();
                b.create_or_ref(
                    ItemKind::Project,
                    &name,
                    body,
                    "a new project from the message",
                    &[],
                );
            }
        }
    }
    Ok(())
}

/// The aliases a known person carries after the message: what they have plus the new
/// ones that belong to nobody else. An incoming name that already belongs to another
/// person (after fold) is **not** added — filing never creates the collision —
/// and comes back in `skipped` so the summary can note it. The person's own
/// title and the names they already carry are simply not new.
fn merged_aliases(known: &Known, item: &Item, incoming: &[String]) -> (Vec<String>, Vec<String>) {
    let key = fold(&item.title);
    let mut kept = item.aliases.clone();
    let mut carried: BTreeSet<String> = kept.iter().map(|alias| fold(alias)).collect();
    carried.insert(key);
    let mut skipped: Vec<String> = Vec::new();
    for alias in normalize(incoming) {
        let folded = fold(&alias);
        if carried.contains(&folded) {
            continue;
        }
        let belongs_to_another = match known.person(&alias) {
            PersonMatch::One(other) => other.id != item.id,
            PersonMatch::Ambiguous(_) => true,
            PersonMatch::None => false,
        };
        if belongs_to_another {
            skipped.push(alias);
        } else {
            carried.insert(folded);
            kept.push(alias);
        }
    }
    (kept, skipped)
}

/// The aliases a new person gets from the message: normalized, without anything that
/// folds to their own name, and without any name another person already carries —
/// those come back in `skipped`.
fn new_aliases(known: &Known, name: &str, incoming: &[String]) -> (Vec<String>, Vec<String>) {
    let mut carried: BTreeSet<String> = [fold(name)].into_iter().collect();
    let mut kept: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for alias in normalize(incoming) {
        let folded = fold(&alias);
        if carried.contains(&folded) {
            continue;
        }
        if matches!(known.person(&alias), PersonMatch::None) {
            carried.insert(folded);
            kept.push(alias);
        } else {
            skipped.push(alias);
        }
    }
    (kept, skipped)
}

/// Notes in the receipt the names the message gave that were not added because another
/// person already carries them.
fn note_skipped(b: &mut Builder, person: &str, skipped: &[String]) {
    if skipped.is_empty() {
        return;
    }
    b.warnings.push(format!(
        "the name{} {} for {person} is already another person's and was not added",
        crate::text::plural_s(skipped.len()),
        skipped.join(", ")
    ));
}
