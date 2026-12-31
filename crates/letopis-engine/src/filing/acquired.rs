//! The `acquired` verdict: the message says the user **now has** the shown
//! candidate — bought and received, given, already owns it. The engine applies it in
//! the same filing run (one logged run, undoable): it creates a `Thing` for what the
//! owner has, links the Thing `Replaces` the candidate, and closes the candidate as
//! fulfilled with a dated line — the filing never also files a new want for it. The
//! verdict is the model's structured answer; the words "bought" and friends are never
//! matched in code.

use super::build::Builder;
use super::json::VerdictJson;
use super::verdicts::local_date;
use super::{BODY_CAP, Summary, TITLE_CAP, parse_due, text};
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeOp, ItemPatch, ItemRef, Relation};
use letopis_core::item::{Item, ItemKind, ItemStatus};

/// `acquired`: the Thing for what the user has, the `Replaces` link to the candidate,
/// and the candidate closed as fulfilled with a dated line. Older news never overwrites
/// a newer state (the verdicts' date rule): a message said before the item's last
/// change is kept, with a warning — no Thing is filed. Only a shown intention or task is
/// a want the user can now have; any other kind keeps its place, with a warning. The
/// verdict may carry the thing's status — `lent` or `broken`: the filed
/// Thing gets it and the want still closes as achieved; any other status is ignored and
/// logged, like a `changes` verdict's.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the verdict translation reads, plus the two accumulators"
)]
pub(super) fn acquired(
    verdict: &VerdictJson,
    item: &Item,
    capture: &Capture,
    older_news: bool,
    url: Option<String>,
    tz: &TimeZone,
    b: &mut Builder,
    summary: &mut Summary,
) {
    if older_news {
        b.warnings.push(format!(
            "kept \"{}\": the message is older than its last change",
            item.title
        ));
        return;
    }
    let Some(status) = fulfilled_status(item.kind) else {
        b.warnings.push(format!(
            "kept \"{}\": only an intention or a task can be acquired",
            item.title
        ));
        return;
    };
    // When the user got the thing: the date the message states — a due shape,
    // resolved from the capture's own time like every other date —
    // the capture's local date, the same date the `acquired` verdict uses (R14) —
    // when the message states none.
    let said_date = local_date(capture.input.said_at, tz);
    let acquired_at = verdict
        .acquired
        .as_ref()
        .and_then(|due| parse_due(due, "acquisition date", capture.input.said_at, tz))
        .unwrap_or(said_date);
    // The Thing: the model's title when it gives one, the candidate's otherwise; the
    // specs in the body when the verdict gives them.
    let title = text(verdict.title.as_deref())
        .map(|t| crate::text::cut(&t, TITLE_CAP))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| item.title.clone());
    // One message must not file two Things for the same object: a
    // Thing this filing already created — from an earlier `acquired` verdict or an
    // `items` entry — with the same folded title is reused, linked `Replaces` to this
    // candidate instead of creating a second one.
    // The thing the user got can be lent or broken: "the helping
    // hands broke one arm" — the filed Thing carries that status, and the want
    // still closes as achieved. Any other status is ignored and logged, like a
    // `changes` verdict's (an internal filing note, never a receipt
    // line).
    let thing_status =
        text(verdict.status.as_deref()).and_then(|raw| match ItemStatus::parse(&raw) {
            Ok(status @ (ItemStatus::Lent | ItemStatus::Broken)) => Some(status),
            Ok(status) => {
                tracing::info!(
                    capture = %capture.id,
                    item = %item.id,
                    status = %status.as_str(),
                    "ignored a status an acquired thing cannot carry"
                );
                None
            }
            Err(_) => {
                tracing::info!(
                    capture = %capture.id,
                    item = %item.id,
                    status = raw,
                    "ignored an unknown status on an acquired verdict"
                );
                None
            }
        });
    let thing = match b.thing_ref(&title) {
        Some(existing) => {
            // A Thing this filing already made takes the flag too.
            b.raise_new(existing, verdict.sensitive);
            // The verdict's status (lent or broken) lands on this
            // filing's draft when it carries none; a draft that already carries a
            // different one keeps it, and the clash is logged.
            if let ItemRef::New(index) = existing
                && let Some(ChangeOp::Create { draft, .. }) = b.ops.get_mut(index)
            {
                match (draft.status, thing_status) {
                    (None, Some(status)) => draft.status = Some(status),
                    (Some(filed), Some(status)) if filed != status => {
                        tracing::info!(
                            capture = %capture.id,
                            item = %item.id,
                            status = %status.as_str(),
                            "a reused Thing keeps the status this filing already gave it"
                        );
                    }
                    _ => {}
                }
            }
            existing
        }
        None => {
            let mut draft = b.draft_for(ItemKind::Thing, &title);
            b.mark_draft(&mut draft, verdict.sensitive);
            draft.body = text(verdict.details.as_deref())
                .map(|d| crate::text::cut(&d, BODY_CAP))
                .unwrap_or_default();
            // price, url, person and project carry over from the candidate; the
            // verdict's own price and link stand when it gives them (the link already
            // validated as shown, R12).
            draft.price = text(verdict.price.as_deref()).or_else(|| item.price.clone());
            draft.url = url.clone().or_else(|| item.url.clone());
            draft.person = item.person.map(ItemRef::Existing);
            draft.project = item.project.map(ItemRef::Existing);
            draft.acquired = Some(acquired_at);
            // The status the verdict carries when the thing arrives lent or
            // broken; `None` keeps the kind's default (owned).
            draft.status = thing_status;
            let index = b.push(ChangeOp::Create {
                draft,
                reason: "the owner has it now: a new thing from the message".to_string(),
            });
            b.note_thing(&title, ItemRef::New(index));
            b.created.push((ItemKind::Thing, title));
            ItemRef::New(index)
        }
    };
    // The Thing replaces the want it came from.
    b.push(ChangeOp::Link {
        from: thing,
        to: ItemRef::Existing(item.id),
        relation: Relation::Replaces,
        reason: "the thing the owner has replaces the want".to_string(),
    });
    // The candidate closes fulfilled, with a dated line — never rewritten as if it
    // never was; its link stands when the verdict carries one.
    let line = match text(verdict.details.as_deref()) {
        Some(note) => format!("{note} ({said_date})"),
        None => format!("acquired ({said_date})"),
    };
    let mut body = item.body.trim().to_string();
    if !body.is_empty() {
        body.push('\n');
    }
    body.push_str(&line);
    b.push(ChangeOp::Update {
        id: item.id,
        patch: ItemPatch {
            status: Some(status),
            body: Some(body),
            url: url.map(Some),
            ..ItemPatch::default()
        },
        reason: format!("the message says the owner has it: {line}"),
    });
    summary
        .closed
        .push(format!("{} → {}", item.title, status.as_str()));
}

/// The status a fulfilled candidate closes to: `Achieved` for an intention, `Done` for
/// a task — the first fulfilled status the kind allows. `None` for any other kind: only
/// a shown intention or task is a want the user can now have.
fn fulfilled_status(kind: ItemKind) -> Option<ItemStatus> {
    if !matches!(kind, ItemKind::Intention | ItemKind::Task) {
        return None;
    }
    [ItemStatus::Achieved, ItemStatus::Done]
        .into_iter()
        .find(|status| kind.statuses().contains(status))
}
