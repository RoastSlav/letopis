//! The user's own facts: what the message says about the user themself —
//! the model's structured reading (`"self"` in the reply), never a word match in code
//! (the user's rule). Each fact becomes a note about the user Person item, so the
//! me page and the answer step read it back. The user is made from the reply's name —
//! or, before a name was ever given, from a placeholder Person the user can rename —
//! and marked through the change log (`SetOwner`), in the same set as the facts, so
//! the marker is logged and undone with them.

use super::build::Builder;
use super::json::FilingJson;
use super::known::{PersonMatch, ambiguous_line};
use super::{FACT_CAP, FilingError, Known, TITLE_CAP, text};
use letopis_core::change::{ChangeOp, ItemRef};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;

/// The placeholder owner's title, before the message ever gave a name: neutral,
/// and the user can rename the Person like any other.
const OWNER_PLACEHOLDER: &str = "the owner";

/// Step 1b: the facts about the user, after people and projects. A fact is a note
/// about the user Person item; the body carries the fact whole (a `changes` verdict
/// on a later message keeps the older value as a dated line there — superseded,
/// never overwritten). The created notes ride in the builder's `created`, so the
/// summary lists them like any other create.
pub(super) fn self_facts(
    json: &FilingJson,
    owner: Option<ItemId>,
    known: &Known,
    b: &mut Builder,
) -> Result<(), FilingError> {
    let Some(self_json) = &json.self_ else {
        return Ok(());
    };
    // An ambiguous owner name marks nobody — the receipt names the
    // candidates and the user says who they meant in conversation — but the user's
    // facts are still kept, as notes linked to nobody, until then. Without the check,
    // the placeholder owner below would be marked by mistake.
    let mut ambiguous_owner = false;
    if owner.is_none()
        && let Some(name) = text(self_json.name.as_deref())
    {
        let name = crate::text::cut(name.trim(), TITLE_CAP);
        if let PersonMatch::Ambiguous(candidates) = known.person(&name) {
            b.warn_once(ambiguous_line(&name, &candidates));
            ambiguous_owner = true;
        }
    }
    let mut owner_ref = if ambiguous_owner {
        None
    } else {
        resolve_owner(self_json, owner, known, b)
    };
    if !ambiguous_owner && owner_ref.is_none() && super::trimmed(&self_json.facts).next().is_some()
    {
        // A fact with no owner and no name: the fact is still kept — on the placeholder
        // owner, who the message will rename. Nothing is dropped
        // for lack of a name.
        owner_ref = Some(b.create_or_ref(
            ItemKind::Person,
            OWNER_PLACEHOLDER,
            String::new(),
            "the owner, before the message gave a name",
            &[],
        ));
    }
    if let Some(owner_ref) = owner_ref
        && owner.is_none()
        && !ambiguous_owner
    {
        // The marker rides through the change log: in the
        // same set as the facts, so it is logged and undone with them — undoing the
        // filing that made the user clears the marker too.
        b.push(ChangeOp::SetOwner {
            owner: owner_ref,
            reason: "the owner of the me page".to_string(),
        });
    }
    for fact in super::trimmed(&self_json.facts) {
        let fact = crate::text::cut(fact, FACT_CAP);
        let title = crate::text::cut(&fact, TITLE_CAP);
        let mut draft = b.draft_for(ItemKind::Note, &title);
        b.mark_draft(&mut draft, self_json.sensitive);
        draft.person = owner_ref;
        draft.body = fact;
        let reason = if owner_ref.is_some() {
            "a fact about the owner from the message".to_string()
        } else {
            // The user's name fits several people — the fact is
            // kept unlinked until the user says who they meant.
            "a fact about the owner, kept unlinked until the owner says which person they meant"
                .to_string()
        };
        b.push(ChangeOp::Create { draft, reason });
        b.created.push((ItemKind::Note, title));
    }
    Ok(())
}

/// The user Person item's ref: the kv-marked one when the store knows it, the known
/// Person named in the reply when there is one, else a new Person this filing creates
/// (the same one a `people` entry with the name would make — the builder dedupes).
/// `None` when there is no owner and no name.
fn resolve_owner(
    self_json: &super::json::SelfJson,
    owner: Option<ItemId>,
    known: &Known,
    b: &mut Builder,
) -> Option<ItemRef> {
    if let Some(id) = owner {
        return Some(ItemRef::Existing(id));
    }
    let name = text(self_json.name.as_deref())?;
    let name = crate::text::cut(name.trim(), TITLE_CAP);
    if name.is_empty() {
        return None;
    }
    b.note_person(&name);
    match known.person(&name) {
        PersonMatch::One(person) => return Some(ItemRef::Existing(person.id)),
        // `self_facts` has already warned and stopped on an ambiguous name, so
        // this is the defensive path: no owner, no marker.
        PersonMatch::Ambiguous(_) => return None,
        PersonMatch::None => {}
    }
    Some(b.create_or_ref(
        ItemKind::Person,
        &name,
        String::new(),
        "the owner, from the message",
        &[],
    ))
}
