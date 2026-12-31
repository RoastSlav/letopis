//! The merge: what Accept applies when the user says two Person items are the
//! same person. One change set, applied as a user run, logged and undoable whole:
//! the removed person's items re-pointed to the kept one, the other title united as an
//! alias of the kept person, the two marked [`Relation::SameAs`] — the relation kept
//! after a merge — and the other person removed (never hard-deleted, so undo brings
//! both back). Which person is kept: more linked items wins; a tie goes
//! to the older one.

use super::Candidate;
use letopis_core::aliases::{MAX_ALIASES, fold};
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, Relation, RunKind};
use letopis_core::item::ItemStatus;
use std::cmp::Ordering;

/// Which person the merge keeps, and which it removes: more
/// linked items wins; a tie goes to the older one; an exact tie to the smaller id, so
/// the same pair always merges the same way.
#[must_use]
pub fn pick<'a>(a: &'a Candidate, b: &'a Candidate) -> (&'a Candidate, &'a Candidate) {
    match b.items.len().cmp(&a.items.len()) {
        // `b` has more linked items: it keeps.
        Ordering::Greater => (b, a),
        Ordering::Less => (a, b),
        Ordering::Equal => match a.person.created_at.cmp(&b.person.created_at) {
            // `b` is older: it keeps.
            Ordering::Greater => (b, a),
            Ordering::Less => (a, b),
            Ordering::Equal => {
                if a.person.id <= b.person.id {
                    (a, b)
                } else {
                    (b, a)
                }
            }
        },
    }
}

/// The merge change set, in order:
///
/// 1. every item of the removed person (not already removed) re-pointed to the kept
///    one — the `person` field, the structured link;
/// 2. the removed person's title united as an alias of the kept one — and the
///    removed person's own aliases after it — when the kept one does not already
///    carry them (fold-equal). Over the cap the oldest existing aliases drop first;
///    the incoming names are never dropped;
/// 3. a [`Relation::SameAs`] link between the two — the relation the merge keeps;
/// 4. the removed person removed — a status, never a hard delete, so the run undoes.
#[must_use]
pub fn change(kept: &Candidate, removed: &Candidate) -> ChangeSet {
    let mut ops: Vec<ChangeOp> = Vec::new();
    let why = format!("the same person as {}", kept.person.title);
    // 1. The items re-pointed to the kept person.
    for item in &removed.items {
        if item.person != Some(removed.person.id) || item.status == ItemStatus::Removed {
            continue;
        }
        ops.push(ChangeOp::Update {
            id: item.id,
            patch: ItemPatch {
                person: Some(Some(ItemRef::Existing(kept.person.id))),
                ..ItemPatch::default()
            },
            reason: why.clone(),
        });
    }
    // 2. The other title becomes an alias of the kept person — and the removed
    //    person's own aliases follow it. The incoming names
    //    are never dropped over the cap: the oldest existing aliases go first.
    let title = &removed.person.title;
    let mut incoming: Vec<String> = Vec::new();
    if !kept
        .person
        .aliases
        .iter()
        .any(|alias| fold(alias) == fold(title))
    {
        incoming.push(title.clone());
    }
    for alias in &removed.person.aliases {
        let clash = incoming.iter().any(|a| fold(a) == fold(alias))
            || kept.person.aliases.iter().any(|a| fold(a) == fold(alias));
        if !clash {
            incoming.push(alias.clone());
        }
    }
    if !incoming.is_empty() {
        // The cap holds: the incoming names stay whole, the oldest existing
        // aliases — the front of the appended list — drop first.
        let keep_existing = MAX_ALIASES.saturating_sub(incoming.len());
        let from = kept.person.aliases.len().saturating_sub(keep_existing);
        let mut aliases = kept.person.aliases[from..].to_vec();
        aliases.extend(incoming);
        ops.push(ChangeOp::Update {
            id: kept.person.id,
            patch: ItemPatch {
                aliases: Some(aliases),
                ..ItemPatch::default()
            },
            reason: "the merged person's other name".to_string(),
        });
    }
    // 3. The same-person relation, kept after the merge.
    ops.push(ChangeOp::Link {
        from: ItemRef::Existing(removed.person.id),
        to: ItemRef::Existing(kept.person.id),
        relation: Relation::SameAs,
        reason: "the same person, merged".to_string(),
    });
    // 4. The other person removed — by state, undoable.
    ops.push(ChangeOp::Remove {
        id: removed.person.id,
        reason: format!("the same person as {}; merged", kept.person.title),
    });
    ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ids::ItemId;
    use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};

    /// An item of `kind` and `title`, created at `created`.
    fn item_of(kind: ItemKind, title: &str, created: &str) -> Item {
        Item {
            id: ItemId::new(),
            kind,
            title: title.to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: kind.default_status(),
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
            created_at: created.parse().unwrap(),
            updated_at: created.parse().unwrap(),
        }
    }

    /// A candidate over a person item, with `items` about them.
    fn candidate(person: Item, items: Vec<Item>) -> Candidate {
        Candidate {
            person,
            items,
            mentioned: None,
        }
    }

    /// The kept person: more linked items wins, whatever the order of the pair.
    #[test]
    fn more_linked_items_keeps() {
        let busy = candidate(
            item_of(ItemKind::Person, "Ivan", "2026-12-01T10:00:00Z"),
            vec![item_of(ItemKind::Task, "one", "2026-12-01T10:00:00Z")],
        );
        let quiet = candidate(
            item_of(ItemKind::Person, "Ivan Petrov", "2026-12-02T10:00:00Z"),
            Vec::new(),
        );
        let (kept, removed) = pick(&busy, &quiet);
        assert_eq!(kept.person.title, "Ivan", "the busier person keeps");
        assert_eq!(removed.person.title, "Ivan Petrov");
        let (kept, _) = pick(&quiet, &busy);
        assert_eq!(kept.person.title, "Ivan", "the order does not matter");
    }

    /// A tie on items goes to the older person.
    #[test]
    fn a_tie_keeps_the_older() {
        let older = candidate(
            item_of(ItemKind::Person, "Ivan", "2026-12-01T10:00:00Z"),
            Vec::new(),
        );
        let newer = candidate(
            item_of(ItemKind::Person, "Ivan Petrov", "2026-12-05T10:00:00Z"),
            Vec::new(),
        );
        let (kept, removed) = pick(&newer, &older);
        assert_eq!(kept.person.title, "Ivan", "the older one keeps");
        assert_eq!(removed.person.title, "Ivan Petrov");
    }

    /// The change set: items re-pointed, the title united as an alias, the same-as
    /// link, the other removed — in that order, and it validates.
    #[test]
    fn the_change_set_merges_in_order() {
        let kept_person = item_of(ItemKind::Person, "Ivan", "2026-12-01T10:00:00Z");
        let kept = candidate(kept_person.clone(), Vec::new());
        let removed_person = item_of(ItemKind::Person, "Ivan Petrov", "2026-12-02T10:00:00Z");
        let mut task = item_of(ItemKind::Task, "Buy the paint", "2026-12-02T11:00:00Z");
        task.person = Some(removed_person.id);
        let removed = candidate(removed_person.clone(), vec![task.clone()]);
        let set = change(&kept, &removed);
        assert!(set.validate().is_ok(), "{:?}", set.validate());
        assert_eq!(set.run, RunKind::User);
        // 1. The task re-pointed to the kept person.
        assert!(matches!(
            &set.ops[0],
            ChangeOp::Update { id, patch, .. }
                if *id == task.id
                    && matches!(&patch.person, Some(Some(ItemRef::Existing(p))) if *p == kept_person.id)
        ));
        // 2. The kept person gains the other title as an alias.
        assert!(matches!(
            &set.ops[1],
            ChangeOp::Update { id, patch, .. }
                if *id == kept_person.id
                    && patch.aliases.as_ref().is_some_and(|a| a.iter().any(|t| t == "Ivan Petrov"))
        ));
        // 3. The same-as link.
        assert!(
            matches!(&set.ops[2], ChangeOp::Link { relation, .. } if *relation == Relation::SameAs)
        );
        // 4. The other person removed.
        assert!(matches!(&set.ops[3], ChangeOp::Remove { id, .. } if *id == removed_person.id));
        assert_eq!(set.ops.len(), 4);
    }

    /// An alias the kept person already carries (fold-equal) is not added twice: only
    /// the link and the remove ride.
    #[test]
    fn an_existing_alias_is_not_added_again() {
        let mut kept_person = item_of(ItemKind::Person, "Ivan", "2026-12-01T10:00:00Z");
        kept_person.aliases = vec!["IVAN PETROV".to_string()];
        let kept = candidate(kept_person, Vec::new());
        let removed = candidate(
            item_of(ItemKind::Person, "Ivan Petrov", "2026-12-02T10:00:00Z"),
            Vec::new(),
        );
        let set = change(&kept, &removed);
        assert_eq!(set.ops.len(), 2, "{:?}", set.ops);
        assert!(matches!(&set.ops[0], ChangeOp::Link { .. }));
        assert!(matches!(&set.ops[1], ChangeOp::Remove { .. }));
    }

    /// Over the cap the oldest existing aliases drop first — the
    /// incoming title (and the removed person's aliases after it) are never dropped.
    #[test]
    fn the_incoming_title_is_never_dropped() {
        let mut kept_person = item_of(ItemKind::Person, "Ivan", "2026-12-01T10:00:00Z");
        // At the cap, oldest first (aliases are appended).
        kept_person.aliases = (0..MAX_ALIASES).map(|i| format!("Alias{i}")).collect();
        let kept = candidate(kept_person, Vec::new());
        let mut removed_person = item_of(ItemKind::Person, "Ivan Petrov", "2026-12-02T10:00:00Z");
        removed_person.aliases = vec!["Vanyo".to_string()];
        let removed = candidate(removed_person, Vec::new());
        let set = change(&kept, &removed);
        // The alias op is first (no items to re-point).
        let ChangeOp::Update { patch, .. } = &set.ops[0] else {
            panic!("the alias op rides first: {:?}", set.ops);
        };
        let aliases = patch.aliases.as_ref().expect("the aliases patch");
        assert_eq!(aliases.len(), MAX_ALIASES, "the cap holds: {aliases:?}");
        assert!(
            aliases.contains(&"Ivan Petrov".to_string()),
            "the title stays: {aliases:?}"
        );
        assert!(
            aliases.contains(&"Vanyo".to_string()),
            "the removed person's alias stays: {aliases:?}"
        );
        assert!(
            !aliases.iter().any(|a| a == "Alias0"),
            "the oldest existing went first: {aliases:?}"
        );
        assert!(
            aliases
                .iter()
                .any(|a| a == &format!("Alias{}", MAX_ALIASES - 1)),
            "the newest existing stays: {aliases:?}"
        );
    }
}
