//! Turning a validated tidy reply into one change set: every fix applies right
//! away as a `RunKind::Tidy` run, logged and undoable as a whole. Numbers map through
//! the shown items (rule R12); `Confirmed` items are never touched — a change
//! that would touch one is skipped and logged. The duplicate-group half lives in
//! `duplicates.rs` and the flip-flop, undone-change and owner-kind guards in
//! `guards.rs` (the splits keep both files within the 500-line rule).

mod duplicates;
mod guards;

use super::context::ShownCollection;
use super::reply::{DEFAULT_WHY, MergeTopicsJson, RefileJson, TidyReply, WHY_CAP};
use crate::deps::Deps;
use crate::error::EngineError;
use duplicates::duplicate_group;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ItemPatch, ItemRef};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, MAX_TOPICS, Provenance, Topic};
use letopis_core::ports::ItemQuery;
use std::collections::{BTreeMap, BTreeSet};

/// What a tidy night will apply, for the run and the trace message.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The operations, in order: refiles, then topic merges, then duplicate groups, then
    /// collection actions.
    pub ops: Vec<ChangeOp>,
    /// How many refiles are in the plan.
    pub refiled: usize,
    /// How many topic merges are in the plan.
    pub topics_merged: usize,
    /// How many duplicate groups are merged in the plan.
    pub duplicates_merged: usize,
    /// How many collection actions are in the plan.
    pub grouped: usize,
    /// One short line per applied change, for the trace message.
    pub details: Vec<String>,
}

impl Plan {
    /// The count segments of the plan — only the ones that happened, in the order they
    /// apply: "3 refiled", "2 topics merged", "1 duplicate merged", "4 grouped". The
    /// tidy trace and the dream report's line both build on these.
    #[must_use]
    pub fn segments(&self) -> Vec<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.refiled > 0 {
            parts.push(format!("{} refiled", self.refiled));
        }
        if self.topics_merged > 0 {
            parts.push(format!(
                "{} {} merged",
                self.topics_merged,
                crate::text::plural_word(self.topics_merged, "topic")
            ));
        }
        if self.duplicates_merged > 0 {
            parts.push(format!(
                "{} {} merged",
                self.duplicates_merged,
                crate::text::plural_word(self.duplicates_merged, "duplicate")
            ));
        }
        if self.grouped > 0 {
            parts.push(format!("{} grouped", self.grouped));
        }
        parts
    }

    /// The dream report's line for the night: what the night applied, e.g.
    /// "tidied 3 (1 refiled · 2 topics merged)". `None` when the plan applied nothing —
    /// the morning's Overnight section then says nothing about tidy.
    #[must_use]
    pub fn report_line(&self) -> Option<String> {
        let total = self.refiled + self.topics_merged + self.duplicates_merged + self.grouped;
        if total == 0 {
            return None;
        }
        Some(format!("tidied {total} ({})", self.segments().join(" · ")))
    }
}

/// Builds the tidy plan from a validated reply: refiles first, then topic merges, then
/// duplicate groups (keep updated, its links re-pointed, duplicates removed), then the
/// collection actions. Changes that would touch a `Confirmed` item are
/// skipped and logged. `now` is the pass's time: the flip-flop guard
/// reads the item histories against it.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading links or topics.
pub async fn build(
    deps: &Deps,
    reply: &TidyReply,
    shown: &[Item],
    collections: &[ShownCollection],
    sensitivity: letopis_core::item::Sensitivity,
    now: Timestamp,
) -> Result<Plan, EngineError> {
    let mut plan = Plan::default();
    // The reply's topic merges, as from → into: every op is built from the same
    // snapshot, so topics set here travel through the merges of the same reply.
    let mut merges: BTreeMap<Topic, Topic> = BTreeMap::new();
    for merge in &reply.merge_topics {
        if let Ok(into) = Topic::parse(&merge.into) {
            for raw in &merge.from {
                if let Ok(topic) = Topic::parse(raw) {
                    merges.insert(topic, into.clone());
                }
            }
        }
    }
    for refile in &reply.refile {
        refile_op(deps, refile, shown, &merges, &mut plan, now).await;
    }
    // The items this reply refiles with a new project: a child re-point must not
    // overwrite that project.
    let mut refiled_with_project: BTreeSet<ItemId> = BTreeSet::new();
    for refile in &reply.refile {
        if refile.project.is_some()
            && let Some(item) = crate::prompt::item_at(shown, refile.item)
        {
            refiled_with_project.insert(item.id);
        }
    }
    for merge in &reply.merge_topics {
        topic_merge_op(deps, merge, &mut plan).await?;
    }
    for duplicate in &reply.duplicates {
        duplicate_group(
            deps,
            duplicate,
            shown,
            &merges,
            &refiled_with_project,
            &mut plan,
        )
        .await?;
    }
    super::collections::build(
        deps,
        &reply.collections,
        shown,
        collections,
        sensitivity,
        &mut plan,
    )
    .await?;
    Ok(plan)
}

/// The model's reason, trimmed and capped; the default when the model gave none.
pub(super) fn why_text(why: &str) -> String {
    let trimmed = why.trim();
    if trimmed.is_empty() {
        return DEFAULT_WHY.to_string();
    }
    trimmed.chars().take(WHY_CAP).collect()
}

/// One refile: an `Update` with the new kind, project and/or topics. A confirmed item
/// is skipped (logged). A kind change touching a thing — the item is a thing, or the
/// new kind is one — is skipped (logged): a thing stays a thing, its project and topics
/// refiles still apply. A kind the user set last (a not-undone `User` run) stands the
/// same way. A kind change whose status the new kind cannot have moves the
/// status to the new kind's default — the item stays live, its history is untouched.
/// A refile that would reverse tidy's own change to the same field within
/// [`guards::FLIP_FLOP_WINDOW`], or repeat a tidy change the user undid, is
/// skipped — no flip-flop, and the user's Undo is a no to that exact change.
async fn refile_op(
    deps: &Deps,
    refile: &RefileJson,
    shown: &[Item],
    merges: &BTreeMap<Topic, Topic>,
    plan: &mut Plan,
    now: Timestamp,
) {
    let Some(target) = crate::prompt::item_at(shown, refile.item) else {
        // Validated before the call; a number that vanished is a bug, not a retry.
        return;
    };
    if target.provenance == Provenance::Confirmed {
        tracing::warn!(item = %target.id, "tidy skipped a refile of a confirmed item");
        return;
    }
    let mut patch = ItemPatch::default();
    if let Some(kind) = refile
        .kind
        .as_deref()
        .and_then(|kind| ItemKind::parse(kind).ok())
        && kind != target.kind
    {
        // A closed item's status is never changed: a kind change
        // would reset it to the new kind's default, reopening or swallowing it.
        if !target.status.is_live() {
            tracing::warn!(
                item = %target.id, status = target.status.as_str(),
                "tidy skipped a kind change on a closed item"
            );
            return;
        }
        // A thing stays a thing: its kind comes from the user saying they have
        // it, never from a refile — the kind half drops out, while the refile's
        // project and topics still apply.
        if target.kind == ItemKind::Thing || kind == ItemKind::Thing {
            tracing::warn!(item = %target.id, "tidy skipped a kind change on a thing");
        } else if guards::kind_is_the_owners(deps, target.id).await {
            // The user set the kind last (a card button, `letopis apply`): it stands.
            tracing::warn!(item = %target.id, "tidy skipped a kind change the owner set");
        } else {
            patch.kind = Some(kind);
            if !kind.statuses().contains(&target.status) {
                patch.status = Some(kind.default_status());
            }
            // Strength belongs to intentions alone: leaving that kind clears it, or the
            // store's field validation would refuse the whole run. Core asks no
            // strength of a new intention, so becoming one needs nothing set.
            if kind != ItemKind::Intention && target.strength.is_some() {
                patch.strength = Some(None);
            }
        }
    }
    if let Some(number) = refile.project
        && let Some(project) = crate::prompt::item_at(shown, number)
    {
        patch.project = Some(Some(ItemRef::Existing(project.id)));
    }
    if let Some(topics) = &refile.topics {
        // An empty list changes nothing: wiping an item's topics is not a
        // refile, and the prompt says so.
        let parsed = refile_topics(topics, merges);
        if !parsed.is_empty() {
            patch.topics = Some(parsed);
        }
    }
    if patch.is_empty() {
        return;
    }
    // No flip-flop — a refile that would set a field back to the value
    // it had before tidy's own change within the window is skipped.
    if let Some(field) = guards::reverses_own_change(deps, target.id, &patch, now).await {
        tracing::warn!(
            item = %target.id, field,
            "tidy skipped a refile that would flip its own change"
        );
        return;
    }
    // The user's Undo is a no to that exact change: a refile repeating an
    // undone tidy change is skipped, at any age.
    if let Some(field) = guards::repeats_undone_change(deps, target.id, &patch).await {
        tracing::warn!(
            item = %target.id, field,
            "tidy skipped a refile repeating an undone change"
        );
        return;
    }
    plan.details.push(refile_detail(target, &patch));
    plan.refiled += 1;
    plan.ops.push(ChangeOp::Update {
        id: target.id,
        patch,
        reason: why_text(&refile.why),
    });
}

/// One refile's detail line: `refiled "Car noise" as task (project, topics)`.
fn refile_detail(target: &Item, patch: &ItemPatch) -> String {
    let mut line = format!("refiled \"{}\"", target.title);
    if let Some(kind) = patch.kind {
        line.push_str(&format!(" as {kind}"));
    }
    let mut changes: Vec<&str> = Vec::new();
    if patch.project.flatten().is_some() {
        changes.push("project");
    }
    if patch.topics.is_some() {
        changes.push("topics");
    }
    if !changes.is_empty() {
        line.push_str(&format!(" ({})", changes.join(", ")));
    }
    line
}

/// The refile's topics: parsed, carried through the reply's topic merges (a topic that
/// merges away becomes its `into`), without duplicates, at most [`MAX_TOPICS`].
fn refile_topics(raw: &[String], merges: &BTreeMap<Topic, Topic>) -> Vec<Topic> {
    let mut topics: Vec<Topic> = Vec::new();
    for value in raw {
        if topics.len() >= MAX_TOPICS {
            break;
        }
        if let Ok(topic) = Topic::parse(value) {
            let topic = merges.get(&topic).cloned().unwrap_or(topic);
            if !topics.contains(&topic) {
                topics.push(topic);
            }
        }
    }
    topics
}

/// One topic merge: a `MergeTopics` op, which retags every item carrying one of `from`.
/// A merge is skipped (logged) when a `Confirmed` item carries one of the topics — the
/// retag would change a confirmed item.
async fn topic_merge_op(
    deps: &Deps,
    merge: &MergeTopicsJson,
    plan: &mut Plan,
) -> Result<(), EngineError> {
    let from: Vec<Topic> = merge
        .from
        .iter()
        .filter_map(|topic| Topic::parse(topic).ok())
        .collect();
    let Some(into) = Topic::parse(&merge.into).ok() else {
        return Ok(()); // Validated before the call.
    };
    if from.is_empty() || from.contains(&into) {
        return Ok(());
    }
    // One batched read: the items carrying any of the `from` topics —
    // `ItemQuery.topics` is an OR across topics, one query instead of one per topic.
    let tagged = deps
        .store
        .list_items(&ItemQuery {
            topics: from.clone(),
            include_closed: true,
            ..ItemQuery::default()
        })
        .await?;
    if tagged
        .iter()
        .any(|item| item.provenance == Provenance::Confirmed)
    {
        tracing::warn!(topics = ?from, "tidy skipped a topic merge: a confirmed item carries it");
        return Ok(());
    }
    let spellings: Vec<String> = from.iter().map(ToString::to_string).collect();
    plan.details
        .push(format!("merged {} into {into}", spellings.join(", ")));
    plan.topics_merged += 1;
    plan.ops.push(ChangeOp::MergeTopics {
        from,
        into,
        reason: why_text(&merge.why),
    });
    Ok(())
}
