//! The tidy model's output (rule R13): the JSON shape the `tidy` role answers with,
//! parsed once at the boundary and validated against the items the prompt showed. The
//! model refers to items only by their numbers (rule R12); code maps them back.

use super::context::ShownCollection;
use letopis_core::collection::MAX_NAME_CHARS;
use letopis_core::item::{Item, ItemKind, Topic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

/// Longest `why` a tidy reply may carry (it goes into the change log and the chat line).
pub const WHY_CAP: usize = 200;
/// Most refiles one night may apply.
pub const MAX_REFILES: usize = 20;
/// Most topic merges one night may apply.
pub const MAX_TOPIC_MERGES: usize = 10;
/// Most duplicate groups one night may merge.
pub const MAX_DUPLICATES: usize = 10;
/// Most collection actions one night may apply.
pub const MAX_COLLECTION_ACTIONS: usize = 5;
/// A new collection needs at least this many members.
pub const MIN_NEW_MEMBERS: usize = 3;
/// The reason used when the model gave none.
pub(crate) const DEFAULT_WHY: &str = "tidied overnight";

/// Why a tidy reply was refused; the step gives the model one repair attempt (R13).
#[derive(Debug, Error)]
pub enum TidyError {
    /// The reply names a number that is not in the list.
    #[error("item number {0} is not in the list")]
    UnknownNumber(usize),
    /// The reply broke a rule of the tidy.
    #[error("{0}")]
    Invalid(String),
}

/// One refile: the item's number, and what to change (a `null` leaves the field alone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefileJson {
    /// The item's number in the prompt.
    pub item: usize,
    /// A new kind from the fixed set, when the kind is wrong.
    #[serde(default)]
    pub kind: Option<String>,
    /// The number of a shown project item, when the project is wrong.
    #[serde(default)]
    pub project: Option<usize>,
    /// Replacement topics, when the topics are wrong.
    #[serde(default)]
    pub topics: Option<Vec<String>>,
    /// Why, in at most [`WHY_CAP`] characters.
    #[serde(default)]
    pub why: String,
}

/// One topic merge: the topics that go away into the one that stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeTopicsJson {
    /// The topic spellings that go away.
    pub from: Vec<String>,
    /// The topic that stays (an existing one, or a new valid topic).
    pub into: String,
    /// Why, in at most [`WHY_CAP`] characters.
    #[serde(default)]
    pub why: String,
}

/// One duplicate group: the item to keep and the items to remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuplicateJson {
    /// The number of the item to keep.
    pub keep: usize,
    /// The numbers of the items to remove (never the kept one).
    #[serde(default)]
    pub remove: Vec<usize>,
    /// Why, in at most [`WHY_CAP`] characters.
    #[serde(default)]
    pub why: String,
}

/// One collection action: group items under a name — an existing collection
/// from the prompt's COLLECTIONS list, or a new one (at least [`MIN_NEW_MEMBERS`] members).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionJson {
    /// The collection name, at most [`MAX_NAME_CHARS`] characters.
    pub name: String,
    /// True when the name is one of the shown collections; false proposes a new one.
    pub existing: bool,
    /// The numbers of the items to add (referenced by number only, rule R12).
    #[serde(default)]
    pub add: Vec<usize>,
    /// Why, in at most [`WHY_CAP`] characters.
    #[serde(default)]
    pub why: String,
}

/// The tidy model's whole reply; empty lists are the normal answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TidyReply {
    /// Refiles decided on.
    #[serde(default)]
    pub refile: Vec<RefileJson>,
    /// Topic merges decided on.
    #[serde(default)]
    pub merge_topics: Vec<MergeTopicsJson>,
    /// Duplicate groups decided on.
    #[serde(default)]
    pub duplicates: Vec<DuplicateJson>,
    /// Collection actions decided on.
    #[serde(default)]
    pub collections: Vec<CollectionJson>,
}

/// Parses the model's reply into a [`TidyReply`], tolerating code fences or a sentence
/// around the JSON (rule R13: the reply is data, parsed once and validated).
///
/// # Errors
///
/// [`TidyError::Invalid`] when the reply is not a JSON object of the tidy shape.
pub fn parse_tidy(text: &str) -> Result<TidyReply, TidyError> {
    crate::reply_json::parse_json_lenient::<TidyReply>(text)
        .map_err(|e| TidyError::Invalid(format!("the reply is not valid JSON: {e}")))
}

/// A `why` of at most [`WHY_CAP`] characters after trimming.
fn why_ok(why: &str, what: &str) -> Result<(), TidyError> {
    let chars = why.trim().chars().count();
    if chars > WHY_CAP {
        return Err(TidyError::Invalid(format!(
            "the why of {what} is {chars} characters; at most {WHY_CAP}"
        )));
    }
    Ok(())
}

/// Validates a reply against what the prompt showed (rule R13): every number is one of
/// the shown items, kinds come only from the fixed set, a project number names a
/// shown project, topics parse, a merge does not merge a topic into itself, a duplicate
/// group keeps and removes items of the same kind and the same sensitivity and
/// never removes its own keep, every item sits in at most one duplicate group, no item
/// is refiled twice or refiled and grouped at once, a refile's project is neither the
/// item itself nor removed by the same reply, collection actions hold their caps and
/// rules, and the nightly caps hold.
///
/// # Errors
///
/// [`TidyError`] with the first broken rule it finds.
pub fn validate(
    reply: &TidyReply,
    shown: &[Item],
    collections: &[ShownCollection],
) -> Result<(), TidyError> {
    validate_caps(reply)?;
    let (grouped, removed_numbers) = duplicate_numbers(reply);
    validate_refiles(reply, shown, &grouped, &removed_numbers)?;
    validate_topic_merges(reply)?;
    validate_duplicate_groups(reply, shown)?;
    validate_collections(reply, shown, collections, &removed_numbers)?;
    Ok(())
}

/// The nightly caps: how many refiles, topic merges, duplicate groups and collection
/// actions one reply may carry.
fn validate_caps(reply: &TidyReply) -> Result<(), TidyError> {
    if reply.refile.len() > MAX_REFILES {
        return Err(TidyError::Invalid(format!(
            "{} refiles; at most {MAX_REFILES} per night",
            reply.refile.len()
        )));
    }
    if reply.merge_topics.len() > MAX_TOPIC_MERGES {
        return Err(TidyError::Invalid(format!(
            "{} topic merges; at most {MAX_TOPIC_MERGES} per night",
            reply.merge_topics.len()
        )));
    }
    if reply.duplicates.len() > MAX_DUPLICATES {
        return Err(TidyError::Invalid(format!(
            "{} duplicate groups; at most {MAX_DUPLICATES} per night",
            reply.duplicates.len()
        )));
    }
    if reply.collections.len() > MAX_COLLECTION_ACTIONS {
        return Err(TidyError::Invalid(format!(
            "{} collection actions; at most {MAX_COLLECTION_ACTIONS} per night",
            reply.collections.len()
        )));
    }
    Ok(())
}

/// The items a duplicate group touches, precomputed: every op of one reply is built
/// from the same snapshot, so an item refiled and grouped (or set as a project that
/// gets removed) would have its ops overwrite each other.
fn duplicate_numbers(reply: &TidyReply) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let mut grouped: BTreeSet<usize> = BTreeSet::new();
    let mut removed_numbers: BTreeSet<usize> = BTreeSet::new();
    for duplicate in &reply.duplicates {
        grouped.insert(duplicate.keep);
        for number in &duplicate.remove {
            grouped.insert(*number);
            removed_numbers.insert(*number);
        }
    }
    (grouped, removed_numbers)
}
/// Every refile: its number is a shown item, its kind and topics parse, its project is
/// a shown project the reply does not remove, and it is not in a duplicate group or
/// refiled twice.
fn validate_refiles(
    reply: &TidyReply,
    shown: &[Item],
    grouped: &BTreeSet<usize>,
    removed_numbers: &BTreeSet<usize>,
) -> Result<(), TidyError> {
    let mut refiled: BTreeSet<usize> = BTreeSet::new();
    for refile in &reply.refile {
        let target = crate::prompt::item_at(shown, refile.item)
            .ok_or(TidyError::UnknownNumber(refile.item))?;
        if !refiled.insert(refile.item) {
            return Err(TidyError::Invalid(format!(
                "item number {} is refiled twice",
                refile.item
            )));
        }
        if grouped.contains(&refile.item) {
            return Err(TidyError::Invalid(format!(
                "item number {} is both refiled and in a duplicate group",
                refile.item
            )));
        }
        if let Some(kind) = &refile.kind {
            ItemKind::parse(kind)
                .map_err(|e| TidyError::Invalid(format!("refile of \"{}\": {e}", target.title)))?;
        }
        if let Some(number) = refile.project {
            if number == refile.item {
                return Err(TidyError::Invalid(format!(
                    "the refile of \"{}\" points its project at itself",
                    target.title
                )));
            }
            let project =
                crate::prompt::item_at(shown, number).ok_or(TidyError::UnknownNumber(number))?;
            if project.kind != ItemKind::Project {
                return Err(TidyError::Invalid(format!(
                    "the project of \"{}\" is number {number}, which is not a shown project",
                    target.title
                )));
            }
            if removed_numbers.contains(&number) {
                return Err(TidyError::Invalid(format!(
                    "the project of \"{}\" is an item the same reply removes",
                    target.title
                )));
            }
        }
        if let Some(topics) = &refile.topics {
            for topic in topics {
                Topic::parse(topic).map_err(|e| {
                    TidyError::Invalid(format!("refile of \"{}\": {e}", target.title))
                })?;
            }
        }
        why_ok(&refile.why, &format!("refile of \"{}\"", target.title))?;
    }
    Ok(())
}
/// Every topic merge: its topics parse, and it does not merge a topic into itself.
fn validate_topic_merges(reply: &TidyReply) -> Result<(), TidyError> {
    for merge in &reply.merge_topics {
        if merge.from.is_empty() {
            return Err(TidyError::Invalid("a topic merge has no topics".into()));
        }
        let from: Vec<Topic> = merge
            .from
            .iter()
            .map(|topic| Topic::parse(topic))
            .collect::<Result<_, _>>()
            .map_err(|e| TidyError::Invalid(format!("a topic merge: {e}")))?;
        let into = Topic::parse(&merge.into)
            .map_err(|e| TidyError::Invalid(format!("a topic merge: {e}")))?;
        if from.contains(&into) {
            return Err(TidyError::Invalid(
                "a topic merge cannot merge a topic into itself".into(),
            ));
        }
        why_ok(&merge.why, "a topic merge")?;
    }
    Ok(())
}
/// Every duplicate group: its keep and removes are shown items, it removes at least
/// one, no item is in two groups, the group keeps one kind and one sensitivity,
/// and never removes its own keep.
fn validate_duplicate_groups(reply: &TidyReply, shown: &[Item]) -> Result<(), TidyError> {
    let mut used: BTreeSet<usize> = BTreeSet::new();
    for duplicate in &reply.duplicates {
        let keep = crate::prompt::item_at(shown, duplicate.keep)
            .ok_or(TidyError::UnknownNumber(duplicate.keep))?;
        if duplicate.remove.is_empty() {
            return Err(TidyError::Invalid(
                "a duplicate group removes nothing".into(),
            ));
        }
        if !used.insert(duplicate.keep) {
            return Err(TidyError::Invalid(format!(
                "item number {} is in two duplicate groups",
                duplicate.keep
            )));
        }
        for number in &duplicate.remove {
            let other =
                crate::prompt::item_at(shown, *number).ok_or(TidyError::UnknownNumber(*number))?;
            if *number == duplicate.keep {
                return Err(TidyError::Invalid(
                    "a duplicate group's remove contains its keep".into(),
                ));
            }
            if other.kind != keep.kind {
                return Err(TidyError::Invalid(format!(
                    "the duplicate group of \"{}\" removes \"{}\", a different kind",
                    keep.title, other.title
                )));
            }
            // the kept item absorbs the removed ones' bodies, so a group may only
            // merge items of the same sensitivity — Sensitive text must never land on a
            // Normal item (and from there reach the vault, embeddings and cloud prompts).
            if other.sensitivity != keep.sensitivity {
                return Err(TidyError::Invalid(format!(
                    "the duplicate group of \"{}\" mixes sensitivities; a Sensitive \
                     item cannot merge into a Normal one",
                    keep.title
                )));
            }
            if !used.insert(*number) {
                return Err(TidyError::Invalid(format!(
                    "item number {number} is in two duplicate groups"
                )));
            }
        }
        why_ok(
            &duplicate.why,
            &format!("duplicate group of \"{}\"", keep.title),
        )?;
    }
    Ok(())
}
/// Every collection action: its name is used once, its numbers are shown items the
/// reply does not remove, a new collection has enough members, and it names either a
/// shown collection or a new one.
fn validate_collections(
    reply: &TidyReply,
    shown: &[Item],
    collections: &[ShownCollection],
    removed_numbers: &BTreeSet<usize>,
) -> Result<(), TidyError> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for action in &reply.collections {
        let name = action.name.trim();
        if name.is_empty() {
            return Err(TidyError::Invalid("a collection action has no name".into()));
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(TidyError::Invalid(format!(
                "the collection name is {} characters; at most {MAX_NAME_CHARS}",
                name.chars().count()
            )));
        }
        if !names.insert(name.to_lowercase()) {
            return Err(TidyError::Invalid(format!(
                "the name {name:?} is used by two collection actions"
            )));
        }
        let mut listed: BTreeSet<usize> = BTreeSet::new();
        for number in &action.add {
            crate::prompt::item_at(shown, *number).ok_or(TidyError::UnknownNumber(*number))?;
            if !listed.insert(*number) {
                return Err(TidyError::Invalid(format!(
                    "item number {number} is listed twice in the collection {name:?}"
                )));
            }
            if removed_numbers.contains(number) {
                return Err(TidyError::Invalid(format!(
                    "item number {number} in the collection {name:?} is removed by the same \
                     reply"
                )));
            }
        }
        if !action.existing && action.add.len() < MIN_NEW_MEMBERS {
            return Err(TidyError::Invalid(format!(
                "the new collection {name:?} has {} members; a new collection needs at least \
                 {MIN_NEW_MEMBERS}",
                action.add.len()
            )));
        }
        let folded = name.to_lowercase();
        // Unicode case folding everywhere: "Поездка" and "поездка" are
        // the same name, as the stores' unique index and the memory store treat them.
        let shown_match = collections
            .iter()
            .any(|shown_collection| shown_collection.collection.name.to_lowercase() == folded);
        if action.existing && !shown_match {
            return Err(TidyError::Invalid(format!(
                "no shown collection is named {name:?}"
            )));
        }
        if !action.existing && shown_match {
            return Err(TidyError::Invalid(format!(
                "a shown collection is already named {name:?}; mark it existing or choose \
                 another name"
            )));
        }
        why_ok(&action.why, &format!("the collection {name:?}"))?;
    }
    Ok(())
}
