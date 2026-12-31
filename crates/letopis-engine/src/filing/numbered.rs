//! Steps 2 and 3 of the filing translation (split for R7): the new items and the
//! updates by number — the parts of the reply that carry numbers back to stored items
//! (rule R12), including the `waits_for` link of.

use super::build::Builder;
use super::dedupe;
use super::json::{UpdateJson, UpdateRepeat};
use super::map::map_status;
use super::verdicts;
use super::{
    BODY_CAP, FilingError, FilingJson, Known, Summary, TITLE_CAP, parse_due, text, url_was_shown,
};
use crate::context::{FilingContext, NumberedItem};
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeOp, ItemPatch, ItemRef, Relation};
use letopis_core::item::{Item, ItemKind, MAX_TOPICS, Topic};

/// A NUMBERED ITEMS number resolved to its entry (rule R12: the model only ever
/// sees numbers): numbers start at 1, and a number the list does not have is an
/// error, so the pass can ask for a repair (R13).
fn numbered(
    ctx: &FilingContext,
    number: Option<usize>,
) -> Result<Option<&NumberedItem>, FilingError> {
    let Some(number) = number else {
        return Ok(None);
    };
    let entry = ctx
        .items
        .get(
            number
                .checked_sub(1)
                .ok_or(FilingError::UnknownNumber(number))?,
        )
        .ok_or(FilingError::UnknownNumber(number))?;
    Ok(Some(entry))
}

/// Step 2: one `Create` per new item. Topics are parsed and cut to three, a bad date is
/// dropped with a warning, a URL the model was not shown is dropped (R12), and a person
/// or project name that nobody mentioned yet still creates the Person or Project item it
/// refers to. A new item that is the same thing as a live numbered item — same kind,
/// same title after trimming and case folding — is not created: it is
/// deferred as a duplicate and resolved after the `updates` and verdict steps
/// ([`dedupe::resolve`]).
pub(super) fn items(
    json: &FilingJson,
    ctx: &FilingContext,
    b: &mut Builder,
    known: &Known,
    capture: &Capture,
    candidates: &[Item],
    tz: &TimeZone,
) -> Result<(), FilingError> {
    for (index, item) in json.items.iter().enumerate() {
        let kind = item.kind.to_kind();
        let title = crate::text::cut(item.title.trim(), TITLE_CAP);
        if title.is_empty() {
            return Err(FilingError::Invalid(format!(
                "the {} \"{}\" has no title",
                kind.as_str(),
                item.title
            )));
        }
        // the same thing as a live numbered item is not created —
        // deferred, and resolved once the `updates` and verdict steps have run.
        if let Some(duplicate) = dedupe::duplicate_of(kind, &title, candidates) {
            b.duplicates.push((index, duplicate.id));
            continue;
        }
        let mut draft = b.draft_for(kind, &title);
        b.mark_draft(&mut draft, item.sensitive);
        if item.inferred {
            draft.provenance = letopis_core::item::Provenance::Inferred;
        }
        draft.body = crate::text::cut(&text(item.details.as_deref()).unwrap_or_default(), BODY_CAP);
        draft.topics = parse_topics(&item.topics);
        draft.due = item
            .due
            .as_ref()
            .and_then(|due| parse_due(due, &title, capture.input.said_at, tz));
        draft.due_time = item.due_time;
        if draft.due_time.is_some() && draft.due.is_none() {
            return Err(FilingError::Invalid(format!(
                "the {} \"{title}\" gives a time of day but no date; give it a \"due\" too \
                 or drop the time",
                kind.as_str()
            )));
        }
        if kind == ItemKind::Intention {
            draft.strength = item.strength;
        }
        // A directly-filed Thing carries when the user has it: the
        // capture's local date, the same date the `acquired` verdict uses. No new JSON
        // field — the code stamps it.
        if kind == ItemKind::Thing {
            draft.acquired = Some(verdicts::local_date(capture.input.said_at, tz));
        }
        draft.waiting_on = text(item.waiting_on.as_deref());
        // the item waits for a stored item — the engine links the two;
        // the condition the link gives is decided once, when the set is complete
        // ([`crate::waits::record_met`]), so a condition the
        // message worded stays and nothing here guesses it.
        let waits_for = numbered(ctx, item.waits_for)?;
        // R12: a URL the model was not shown never reaches the store.
        if let Some(url) = text(item.url.as_deref()) {
            if url_was_shown(&url, capture) {
                draft.url = Some(url);
            } else {
                tracing::warn!(url, title, "dropped a URL the model was not shown");
                b.warnings
                    .push(format!("dropped a link that was not in the message: {url}"));
            }
        }
        draft.price = text(item.price.as_deref());
        draft.person = b.resolve(item.person.as_deref(), known, ItemKind::Person);
        draft.project = b.resolve(item.project.as_deref(), known, ItemKind::Project);
        // The model read the date into a recurrence; the code stores it as
        // it is — the change set's validation checks the rule and the anchor
        // date, and a bad one asks for a repair (R13).
        draft.repeat = item.repeat;
        let about = match (draft.repeat, draft.person) {
            (Some(_), Some(person)) => Some(person),
            _ => None,
        };
        // An intention for a person is linked (For) — "a gift
        // idea for a person" is the relation's own doc — so the ideas stay with
        // the person through structure, never through a fixed topic.
        let for_link = if kind == ItemKind::Intention {
            draft.person
        } else {
            None
        };
        let index = b.push(ChangeOp::Create {
            draft,
            reason: format!("new {} from the message", kind.as_str()),
        });
        // the wait for the stored item is a link of its own.
        if let Some(target) = waits_for {
            b.push(ChangeOp::Link {
                from: ItemRef::New(index),
                to: ItemRef::Existing(target.id),
                relation: Relation::WaitsFor,
                reason: format!("{title} waits for {}", target.title),
            });
        }
        // A date that comes back about a person is linked to the person
        // (About), so the person and their dates stay together.
        if let Some(person) = about {
            b.push(ChangeOp::Link {
                from: ItemRef::New(index),
                to: person,
                relation: Relation::About,
                reason: "a date that comes back is about the person".to_string(),
            });
        }
        if let Some(person) = for_link {
            b.push(ChangeOp::Link {
                from: ItemRef::New(index),
                to: person,
                relation: Relation::For,
                reason: "an intention for the person".to_string(),
            });
        }
        b.created.push((kind, title.to_string()));
        // A directly-filed Thing is registered by its folded title, so an `acquired`
        // verdict for the same object reuses this Thing instead of filing a second one.
        if kind == ItemKind::Thing {
            b.note_thing(&title, ItemRef::New(index));
        }
    }
    Ok(())
}

/// The topics that parse, without duplicates, at most [`MAX_TOPICS`].
fn parse_topics(raw: &[String]) -> Vec<Topic> {
    let mut topics: Vec<Topic> = Vec::new();
    for value in raw {
        if topics.len() >= MAX_TOPICS {
            break;
        }
        match Topic::parse(value) {
            Ok(topic) if !topics.contains(&topic) => topics.push(topic),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, topic = value, "dropped an invalid topic"),
        }
    }
    topics
}

/// Step 3: updates by number. The number must be in the numbered list; the status becomes
/// the first status of its kind; empty fields change nothing. `candidates` are the shown
/// items as the store holds them: a `repeat` in an update needs the item's anchor date,
/// and one that leaves it without asks for a repair here rather than having the
/// store refuse the whole set at apply time.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the translation reads, plus known for rename collision checks"
)]
pub(super) fn updates(
    json: &FilingJson,
    ctx: &FilingContext,
    capture: &Capture,
    candidates: &[Item],
    known: &Known,
    b: &mut Builder,
    summary: &mut Summary,
    tz: &TimeZone,
) -> Result<(), FilingError> {
    for update in &json.updates {
        // Numbers start at 1; anything else is not in the list (R12). The kind and title
        // come from the item's data, never re-parsed from its rendered line.
        let entry = ctx
            .items
            .get(
                update
                    .item
                    .checked_sub(1)
                    .ok_or(FilingError::UnknownNumber(update.item))?,
            )
            .ok_or(FilingError::UnknownNumber(update.item))?;
        let title = entry.title.clone();
        let mut patch = ItemPatch::default();
        if let Some(status) = update.status {
            let new = map_status(status, entry.kind)?;
            patch.status = Some(new);
            summary.closed.push(format!("{title} → {}", new.as_str()));
        }
        patch.title = text(update.title.as_deref()).map(|t| crate::text::cut(&t, TITLE_CAP));
        person_rename(&mut patch, entry, candidates, known, b);
        fill_dates(update, entry, &title, capture, candidates, &mut patch, tz)?;
        fill_repeat(update, entry, &title, &mut patch, candidates)?;
        // the item starts waiting for a stored item — link the two; the
        // condition the link gives is decided once, when the set is complete
        // ([`crate::waits::record_met`]). An update that only
        // waits is dropped as empty — the link is its change — but the wait counts as
        // the message changing the item: the raise and the
        // provenance mark see it, as they did before the title moved out of here.
        let waits_for = numbered(ctx, update.waits_for)?;
        commit_update(update, entry, waits_for, patch, candidates, b, summary)?;
    }
    Ok(())
}

/// Renaming a person by number keeps the old title as an alias so the person is found
/// by both names. The old title belongs to this same item, so it is never a
/// conflict; a name another live person already carries is refused, with the
/// same warning style as merged_aliases, and the rename does not happen.
fn person_rename(
    patch: &mut ItemPatch,
    entry: &NumberedItem,
    candidates: &[Item],
    known: &Known,
    b: &mut Builder,
) {
    let Some(new_title) = patch.title.as_ref() else {
        return;
    };
    if entry.kind != ItemKind::Person {
        return;
    }
    let Some(existing) = candidates.iter().find(|item| item.id == entry.id) else {
        return;
    };
    let old_key = letopis_core::aliases::fold(&existing.title);
    let new_key = letopis_core::aliases::fold(new_title);
    if old_key == new_key {
        // Same folded name: only drop a duplicated alias of that name.
        let mut aliases = existing.aliases.clone();
        let before = aliases.len();
        aliases.retain(|a| letopis_core::aliases::fold(a) != new_key);
        if aliases.len() != before {
            patch.aliases = Some(aliases);
        }
        return;
    }
    // A name another live person already carries is refused:
    // same warning style as merged_aliases, and the rename does not happen.
    let conflict = match known.person(new_title) {
        super::known::PersonMatch::One(other) => {
            other.id != entry.id && other.status != letopis_core::item::ItemStatus::Removed
        }
        super::known::PersonMatch::Ambiguous(others) => others
            .iter()
            .any(|o| o.id != entry.id && o.status != letopis_core::item::ItemStatus::Removed),
        super::known::PersonMatch::None => false,
    };
    if conflict {
        b.warnings.push(format!(
            "the name {} for {} is already another person's and was not added",
            new_title, existing.title
        ));
        patch.title = None;
    } else {
        let mut aliases = existing.aliases.clone();
        // Drop the new title from aliases so it isn't duplicated.
        aliases.retain(|a| letopis_core::aliases::fold(a) != new_key);
        let mut carried: std::collections::BTreeSet<String> = aliases
            .iter()
            .map(|a| letopis_core::aliases::fold(a))
            .collect();
        carried.insert(new_key);
        if !carried.contains(&old_key) {
            aliases.push(existing.title.clone());
        }
        if aliases != existing.aliases {
            patch.aliases = Some(aliases);
        }
    }
}

/// The update's body, price, due and time of day: empty fields change nothing, and a
/// time of day reads with its date — the patch may bring a new date, or the item keeps
/// the one it has ("moved to 5 January, same time"); without either, a repair (R13).
fn fill_dates(
    update: &UpdateJson,
    entry: &NumberedItem,
    title: &str,
    capture: &Capture,
    candidates: &[Item],
    patch: &mut ItemPatch,
    tz: &TimeZone,
) -> Result<(), FilingError> {
    patch.body = text(update.details.as_deref()).map(|t| crate::text::cut(&t, BODY_CAP));
    if let Some(price) = text(update.price.as_deref()) {
        patch.price = Some(Some(price));
    }
    patch.due = update
        .due
        .as_ref()
        .and_then(|due| parse_due(due, title, capture.input.said_at, tz))
        .map(Some);
    if let Some(time) = update.due_time {
        let has_date = match &patch.due {
            Some(due) => due.is_some(),
            None => candidates
                .iter()
                .any(|item| item.id == entry.id && item.due.is_some()),
        };
        if !has_date {
            return Err(FilingError::Invalid(format!(
                "the update for {title:?} gives a time of day but no date; give it a \
                 \"due\" too"
            )));
        }
        patch.due_time = Some(Some(time));
    }
    Ok(())
}

/// The update's repeat: the message turns the item's date into one that comes back (or
/// changes how it comes back, or stops it coming back); the whole rule rides as the
/// model read it, and "none" clears the rule. A set rule is checked before it is pushed
/// — an every-0 count or a lead over the cap asks for a repair (R13) here, instead of
/// the store refusing the whole set at apply time — and needs its anchor: the patch
/// sets one, or the item keeps one it has. Without either, the model repairs (R13).
fn fill_repeat(
    update: &UpdateJson,
    entry: &NumberedItem,
    title: &str,
    patch: &mut ItemPatch,
    candidates: &[Item],
) -> Result<(), FilingError> {
    patch.repeat = match update.repeat {
        Some(UpdateRepeat::Set(rule)) => Some(Some(rule)),
        Some(UpdateRepeat::Clear) => Some(None),
        None => None,
    };
    if let Some(UpdateRepeat::Set(rule)) = &update.repeat {
        rule.validate().map_err(|e| {
            FilingError::Invalid(format!(
                "the update for {title:?} sets a repeat that cannot hold: {e}; \
                 give a rule that holds (every-N counts by at least 1, \
                 a lead at most 365 days)"
            ))
        })?;
        // A recurring date needs its anchor: the patch sets one, or the item
        // keeps one it has. Without either, the model repairs (R13).
        let anchor = match &patch.due {
            Some(due) => due.is_some(),
            None => candidates
                .iter()
                .any(|item| item.id == entry.id && item.due.is_some()),
        };
        if !anchor {
            return Err(FilingError::Invalid(format!(
                "the update for {title:?} sets a recurring date but leaves it without an anchor date; give it a \"due\" (the next occurrence)"
            )));
        }
    }
    Ok(())
}

/// The update's waits-for link and its write: the item may not wait for itself; the
/// raise and the user-words mark run on the stored item; an update that changes
/// nothing is dropped; then the Update op and the WaitsFor link, the item
/// is touched — a verdict on the same item later in the reply is dropped with a warning
/// (the update stands) — and the summary lists it.
fn commit_update(
    update: &UpdateJson,
    entry: &NumberedItem,
    waits_for: Option<&NumberedItem>,
    mut patch: ItemPatch,
    candidates: &[Item],
    b: &mut Builder,
    summary: &mut Summary,
) -> Result<(), FilingError> {
    let title = &entry.title;
    if let Some(target) = waits_for
        && target.id == entry.id
    {
        return Err(FilingError::Invalid(format!(
            "the update for {title:?} makes it wait for itself"
        )));
    }
    let changed = waits_for.is_some();
    if let Some(stored) = candidates.iter().find(|item| item.id == entry.id) {
        let changes = changed || !patch.is_empty();
        b.raise_stored(&mut patch, stored, update.sensitive, changes);
        if changes || !patch.is_empty() {
            super::build::owner_words(stored, &mut patch, b.assistant_note);
        }
    }
    if patch.is_empty() && !changed {
        return Ok(());
    }
    if !patch.is_empty() {
        let reason = match patch.status {
            Some(status) => format!("the message says it is {}", status.as_str()),
            None => "updated from the message".to_string(),
        };
        b.push(ChangeOp::Update {
            id: entry.id,
            patch,
            reason,
        });
    }
    if let Some(target) = waits_for {
        b.push(ChangeOp::Link {
            from: ItemRef::Existing(entry.id),
            to: ItemRef::Existing(target.id),
            relation: Relation::WaitsFor,
            reason: format!("{title} waits for {}", target.title),
        });
    }
    // An item an `updates` entry changed is touched — a verdict on
    // the same item later in the reply is dropped with a warning (the update stands).
    b.touched.insert(entry.id);
    summary.updated.push(entry.title.clone());
    Ok(())
}
