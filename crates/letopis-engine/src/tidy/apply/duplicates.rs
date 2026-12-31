//! The duplicate-group half of the tidy plan:
//! one duplicate group keeps one item, merges the others into it, and re-points their
//! links.

use super::{Plan, why_text};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::filing::BODY_CAP;
use crate::tidy::reply::DuplicateJson;
use letopis_core::change::{ChangeOp, ItemPatch, ItemRef, Relation};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, MAX_TOPICS, Provenance, Topic};
use letopis_core::ports::ItemQuery;
use std::collections::{BTreeMap, BTreeSet};

/// One duplicate group: the kept item is updated (the removed bodies appended under a
/// `---` line, the topics unioned, the earliest `due` kept), the removed items' links
/// move to it, and the removed items are removed. A group that touches a `Confirmed`
/// item is skipped whole (logged). Children this reply refiles with a project keep
/// their refiled project.
pub(super) async fn duplicate_group(
    deps: &Deps,
    duplicate: &DuplicateJson,
    shown: &[Item],
    merges: &BTreeMap<Topic, Topic>,
    refiled_with_project: &BTreeSet<ItemId>,
    plan: &mut Plan,
) -> Result<(), EngineError> {
    let Some(keep) = crate::prompt::item_at(shown, duplicate.keep) else {
        return Ok(()); // Validated before the call.
    };
    let Some(removed) = removed_members(shown, duplicate) else {
        return Ok(());
    };
    let Some(removed) = agreeing_members(keep, &removed, plan) else {
        return Ok(()); // Every removed member differs from the keeper; nothing merges.
    };
    if !mergeable_group(keep, &removed) {
        return Ok(());
    }
    let Some((project_children, person_children)) =
        orphaned_children(deps, keep, &removed, refiled_with_project).await?
    else {
        return Ok(()); // A child under the group is confirmed.
    };
    let why = why_text(&duplicate.why);
    keeper_patch_and_ops(
        keep,
        &removed,
        &project_children,
        &person_children,
        merges,
        &why,
        plan,
    );
    // No [`crate::waits::record_met`] here: the removed duplicates
    // are not ends of waits — their links are re-pointed to the keeper and the wait
    // lives on, so a met record would clear a condition that still holds.
    re_point_links(deps, keep, &removed, &why, plan).await?;
    for item in &removed {
        plan.ops.push(ChangeOp::Remove {
            id: item.id,
            reason: why.clone(),
        });
    }
    plan.duplicates_merged += 1;
    let titles: Vec<String> = removed
        .iter()
        .map(|item| format!("\"{}\"", item.title))
        .collect();
    plan.details.push(format!(
        "merged {} into \"{}\"",
        titles.join(", "),
        keep.title
    ));
    Ok(())
}

/// The removed members of a group, deduplicated by id; `None` when the group removes
/// nothing (validated before the call — it removes nothing, so nothing merges).
fn removed_members<'a>(shown: &'a [Item], duplicate: &DuplicateJson) -> Option<Vec<&'a Item>> {
    let mut removed: Vec<&Item> = Vec::new();
    for number in &duplicate.remove {
        if let Some(item) = crate::prompt::item_at(shown, *number)
            && !removed.iter().any(|kept| kept.id == item.id)
        {
            removed.push(item);
        }
    }
    if removed.is_empty() {
        return None;
    }
    Some(removed)
}

/// The removed members whose titles carry the same numbers as the keeper's; the ones
/// that differ are dropped on their own — they stay live — and the drop is noted in the
/// plan, so the trace carries it and it is not only a log line. `None` when nothing
/// agrees.
fn agreeing_members<'a>(
    keep: &Item,
    removed: &[&'a Item],
    plan: &mut Plan,
) -> Option<Vec<&'a Item>> {
    // No hard-coded word lists: two
    // items whose titles carry different digit sequences are not duplicates — "2
    // sensors" vs "3 sensors". That is the one language-neutral check the code makes.
    // Negation, named-thing and condition differences are the model's judgement (the
    // tidy prompt's rules stay); a merge the model lands is logged and undoable.
    let keep_numbers = numbers(&keep.title);
    let mut dropped: Vec<&Item> = Vec::new();
    let mut agreeing: Vec<&Item> = Vec::new();
    for item in removed {
        if keep_numbers != numbers(&item.title) {
            tracing::warn!(
                item = %keep.id,
                other = %item.id,
                "tidy dropped a duplicate member: their numbers differ"
            );
            dropped.push(*item);
        } else {
            agreeing.push(*item);
        }
    }
    for item in &dropped {
        plan.details.push(format!(
            "kept \"{}\" apart from \"{}\": their numbers differ",
            item.title, keep.title
        ));
    }
    if agreeing.is_empty() {
        return None; // Every removed member differs from the keeper; nothing merges.
    }
    Some(agreeing)
}

/// Whether a group may merge at all: it touches no `Confirmed` item and does not
/// mix open and closed items — keeping a closed one and removing an open one (or the
/// reverse) rewrites a lifecycle the user settled.
fn mergeable_group(keep: &Item, removed: &[&Item]) -> bool {
    if keep.provenance == Provenance::Confirmed
        || removed
            .iter()
            .any(|item| item.provenance == Provenance::Confirmed)
    {
        tracing::warn!(item = %keep.id, "tidy skipped a duplicate merge: it touches a confirmed item");
        return false;
    }
    if removed
        .iter()
        .any(|item| item.status.is_live() != keep.status.is_live())
    {
        tracing::warn!(
            item = %keep.id,
            "tidy skipped a duplicate group mixing open and closed items"
        );
        return false;
    }
    true
}

/// The items whose project or person is a removed duplicate: they would be orphaned, so
/// they are re-pointed at the keeper in the same run. `None` when any of them is
/// `Confirmed` — a Confirmed child refuses the whole group. A child refiled with a
/// project keeps that project; its person is still re-pointed, since a refile cannot set
/// one.
async fn orphaned_children(
    deps: &Deps,
    keep: &Item,
    removed: &[&Item],
    refiled_with_project: &BTreeSet<ItemId>,
) -> Result<Option<(Vec<Item>, Vec<Item>)>, EngineError> {
    let mut project_children: Vec<Item> = Vec::new();
    let mut person_children: Vec<Item> = Vec::new();
    for item in removed {
        for child in deps
            .store
            .list_items(&ItemQuery {
                project: Some(item.id),
                include_closed: true,
                ..ItemQuery::default()
            })
            .await?
        {
            if child.id != keep.id
                && !removed.iter().any(|r| r.id == child.id)
                && !refiled_with_project.contains(&child.id)
                && !project_children.iter().any(|c| c.id == child.id)
            {
                project_children.push(child);
            }
        }
        for child in deps
            .store
            .list_items(&ItemQuery {
                person: Some(item.id),
                include_closed: true,
                ..ItemQuery::default()
            })
            .await?
        {
            // No refile skip here: a refile cannot set a person (the refile JSON has no
            // person field), so refileing the child's project never touches its person —
            // the re-point still has to move it off the removed duplicate.
            if child.id != keep.id
                && !removed.iter().any(|r| r.id == child.id)
                && !person_children.iter().any(|c| c.id == child.id)
            {
                person_children.push(child);
            }
        }
    }
    if project_children
        .iter()
        .chain(person_children.iter())
        .any(|child| child.provenance == Provenance::Confirmed)
    {
        tracing::warn!(
            item = %keep.id,
            "tidy skipped a duplicate merge: an item under it is confirmed"
        );
        return Ok(None);
    }
    Ok(Some((project_children, person_children)))
}

/// The keeper's patch (merged bodies, topics, `due`; its own project/person cleared when
/// they point at a removed duplicate) and the re-point ops for the children, in the
/// order the group applies them.
fn keeper_patch_and_ops(
    keep: &Item,
    removed: &[&Item],
    project_children: &[Item],
    person_children: &[Item],
    merges: &BTreeMap<Topic, Topic>,
    why: &str,
    plan: &mut Plan,
) {
    let mut patch = ItemPatch::default();
    merge_bodies(keep, removed, &mut patch);
    merge_topics(keep, removed, merges, &mut patch);
    merge_due(keep, removed, &mut patch);
    // The keeper's own project or person may point at one of the removed duplicates;
    // clearing it keeps the keeper from dangling on a removed item.
    if keep
        .project
        .is_some_and(|id| removed.iter().any(|r| r.id == id))
    {
        patch.project = Some(None);
    }
    if keep
        .person
        .is_some_and(|id| removed.iter().any(|r| r.id == id))
    {
        patch.person = Some(None);
    }
    if !patch.is_empty() {
        plan.ops.push(ChangeOp::Update {
            id: keep.id,
            patch,
            reason: why.to_string(),
        });
    }
    for child in project_children {
        plan.ops.push(ChangeOp::Update {
            id: child.id,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(keep.id))),
                ..ItemPatch::default()
            },
            reason: why.to_string(),
        });
    }
    for child in person_children {
        plan.ops.push(ChangeOp::Update {
            id: child.id,
            patch: ItemPatch {
                person: Some(Some(ItemRef::Existing(keep.id))),
                ..ItemPatch::default()
            },
            reason: why.to_string(),
        });
    }
}

/// The kept item's body gains each removed item's body under a `---` line when it adds
/// text the kept body does not already carry; the result stays within [`BODY_CAP`], and
/// a cut is logged — text past the cap is lost.
fn merge_bodies(keep: &Item, removed: &[&Item], patch: &mut ItemPatch) {
    let mut body = keep.body.clone();
    for item in removed {
        let extra = item.body.trim();
        if extra.is_empty() || body.contains(extra) {
            continue;
        }
        if !body.is_empty() {
            body.push_str("\n---\n");
        }
        body.push_str(extra);
    }
    if body.chars().count() > BODY_CAP {
        tracing::warn!(
            item = %keep.id,
            cap = BODY_CAP,
            "tidy cut a merged body at the cap; the rest is lost"
        );
    }
    let body: String = body.chars().take(BODY_CAP).collect();
    if body != keep.body {
        patch.body = Some(body);
    }
}

/// The kept item's topics become the union with the removed items', carried through the
/// reply's topic merges (a merged-away topic becomes its `into`, so it cannot come back),
/// at most [`MAX_TOPICS`], kept topics first.
fn merge_topics(
    keep: &Item,
    removed: &[&Item],
    merges: &BTreeMap<Topic, Topic>,
    patch: &mut ItemPatch,
) {
    let mut topics: Vec<Topic> = Vec::new();
    for topic in keep
        .topics
        .iter()
        .chain(removed.iter().flat_map(|item| item.topics.iter()))
    {
        let topic = merges.get(topic).cloned().unwrap_or_else(|| topic.clone());
        if topics.len() < MAX_TOPICS && !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    if topics != keep.topics {
        patch.topics = Some(topics);
    }
}

/// The kept item's `due` becomes the earliest of the group's dues.
fn merge_due(keep: &Item, removed: &[&Item], patch: &mut ItemPatch) {
    let mut due = keep.due;
    for item in removed {
        due = match (due, item.due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (None, Some(b)) | (Some(b), None) => Some(b),
            (a, None) => a,
        };
    }
    if due != keep.due {
        patch.due = Some(due);
    }
}

/// The removed items' links move to the kept item, with the same relation and direction
/// relative to it, when the kept item does not already carry that link.
async fn re_point_links(
    deps: &Deps,
    keep: &Item,
    removed: &[&Item],
    why: &str,
    plan: &mut Plan,
) -> Result<(), EngineError> {
    let kept_links = deps.store.links(keep.id).await?;
    let mut planned: Vec<(ItemId, ItemId, Relation)> = Vec::new();
    for item in removed {
        for link in deps.store.links(item.id).await? {
            let (from, to, other) = if link.from == item.id {
                (keep.id, link.to, link.to)
            } else if link.to == item.id {
                (link.from, keep.id, link.from)
            } else {
                continue;
            };
            if from == to {
                continue;
            }
            // A re-pointed link may not land on another item removed in the same group,
            // nor on a Confirmed third party the run cannot change.
            if removed.iter().any(|r| r.id == other) {
                continue;
            }
            let Some(other_item) = deps.store.item(other).await? else {
                continue; // The link points at something the store no longer knows.
            };
            if other_item.provenance == Provenance::Confirmed {
                continue;
            }
            let carried = kept_links
                .iter()
                .any(|l| l.from == from && l.to == to && l.relation == link.relation);
            let already = planned
                .iter()
                .any(|p| p.0 == from && p.1 == to && p.2 == link.relation);
            if carried || already {
                continue;
            }
            planned.push((from, to, link.relation));
            plan.ops.push(ChangeOp::Link {
                from: ItemRef::Existing(from),
                to: ItemRef::Existing(to),
                relation: link.relation,
                reason: why.to_string(),
            });
        }
    }
    Ok(())
}

/// The numbers an item's text carries, as a set: each run of digits, with a decimal
/// part when one follows ("2.5"). "2 sensors" and "3 sensors" differ; "2.5" stays one
/// number, not two. This is the one language-neutral duplicate check:
/// digits only, no word lists — negation and named-thing differences
/// are the model's judgement, carried by the tidy prompt's rules.
fn numbers(text: &str) -> BTreeSet<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut token = String::new();
        while i < chars.len() && chars[i].is_ascii_digit() {
            token.push(chars[i]);
            i += 1;
        }
        // A decimal part only when a digit follows the dot.
        if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
            token.push('.');
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                token.push(chars[i]);
                i += 1;
            }
        }
        out.insert(token);
    }
    out
}
