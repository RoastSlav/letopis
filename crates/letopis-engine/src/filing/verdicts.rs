//! The verdicts: the model gives every shown
//! candidate a verdict — `unrelated`, `repeats`, `changes`, `adds`, `ends`, `pauses`,
//! `acquired` — and the engine applies it in code. Order is decided here by comparing
//! dates, never by the prompt: a message said before an
//! item's last change is older news and never overwrites the newer value.

use super::acquired;
use super::adds;
use super::build::Builder;
use super::json::{Verdict, VerdictJson};
use super::{FilingError, FilingJson, Summary, text, url_was_shown};
use crate::context::FilingContext;
use jiff::tz::TimeZone;
use jiff::{Timestamp, civil::Date};
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus, Strength};
use std::collections::BTreeMap;

/// How many "earlier:" dated lines a `changes` verdict keeps in the body (the deep
/// dive: at most 3; the full history stays in the change log for undo).
const MAX_EARLIER_LINES: usize = 3;

/// Step 5: the verdicts, by number. The number must be in the numbered list; the stored
/// item (from `candidates`) carries the dates and the body the verdicts work on. A
/// Confirmed item is left as it is (a model run may not change it), with a warning.
/// `stated_at` maps each candidate to the newest time it was **stated** — the max
/// `said_at` over its captures, the apply time only when there are none.
/// `tz` is the user's zone: the dated lines carry the local date (R14).
#[allow(
    clippy::too_many_arguments,
    reason = "the verdict application needs the whole filing context: the reply, the context, the capture, the stored candidates, the stated times, the zone, and the two accumulators"
)]
pub(super) fn verdicts(
    json: &FilingJson,
    ctx: &FilingContext,
    capture: &Capture,
    candidates: &[Item],
    stated_at: &BTreeMap<ItemId, Timestamp>,
    tz: &TimeZone,
    b: &mut Builder,
    summary: &mut Summary,
) -> Result<(), FilingError> {
    let by_id: BTreeMap<ItemId, &Item> = candidates.iter().map(|item| (item.id, item)).collect();
    // The verdicts may be absent (an older reply, or one that omitted
    // the key) — then there is nothing to apply here; the quick pass fills the shown
    // candidates as `unrelated` before it gets here.
    for verdict in json.verdicts.as_deref().unwrap_or_default() {
        // Numbers start at 1; anything else is not in the list (R12).
        let entry = ctx
            .items
            .get(
                verdict
                    .item
                    .checked_sub(1)
                    .ok_or(FilingError::UnknownNumber(verdict.item))?,
            )
            .ok_or(FilingError::UnknownNumber(verdict.item))?;
        let Some(item) = by_id.get(&entry.id) else {
            return Err(FilingError::Invalid(format!(
                "the stored item behind number {} is missing",
                verdict.item
            )));
        };
        // A confirmed item is never changed by a model run, so a flag cannot raise it
        // either: the user marks those by plan (`set_sensitivity`).
        if item.provenance == letopis_core::item::Provenance::Confirmed {
            b.warnings.push(format!(
                "kept \"{}\": a confirmed item is never changed",
                entry.title
            ));
            continue;
        }
        // One change per item per filing. An item an `updates` entry already
        // changed, or an earlier verdict already reached — an `unrelated` verdict
        // changes nothing, so it never counts as reached — keeps that first
        // change; a second verdict on the same item is dropped and logged
        // (an internal filing note never reaches the user's receipt).
        if b.touched.contains(&item.id) {
            // The second verdict's change is dropped, but its flag still protects the
            // item. A `repeats` second raises only when it really changes the item, which
            // a dropped repeat never does.
            if verdict.verdict != Verdict::Unrelated {
                b.raise_touched(
                    item,
                    verdict.sensitive,
                    verdict.verdict != Verdict::Repeats,
                    &mut summary.updated,
                );
            }
            tracing::info!(
                capture = %capture.id,
                item = %item.id,
                title = %entry.title,
                "a second verdict on the same item was dropped: the first change stands"
            );
            continue;
        }
        // The code decides order by dates: older news
        // never overwrites a newer state. The comparison is against the newest time
        // the item was **stated** — the max `said_at` over its captures, the apply
        // time only when there are none (`updated_at` is the apply
        // time, and a message said while an earlier one was still being filed is
        // newer news, not older; an import filed today must not block later history).
        let stated = stated_at.get(&item.id).copied().unwrap_or(item.updated_at);
        let older_news = capture.input.said_at < stated;
        // The link the verdict carries: R12 —
        // kept only when the URL was shown to the model, like every other URL. It
        // sets on the item whatever else the verdict does (an `unrelated` verdict
        // says the message has nothing to do with the item, so it carries nothing).
        let url = match text(verdict.url.as_deref()) {
            Some(url) if verdict.verdict != Verdict::Unrelated && url_was_shown(&url, capture) => {
                Some(url)
            }
            Some(url) if verdict.verdict != Verdict::Unrelated => {
                tracing::warn!(url, "dropped a verdict link the model was not shown");
                b.warnings
                    .push(format!("dropped a link that was not in the message: {url}"));
                None
            }
            _ => None,
        };
        let first_op = b.ops.len();
        match verdict.verdict {
            Verdict::Unrelated => {}
            Verdict::Repeats => repeat(item, url, b),
            Verdict::Changes => change(
                verdict, item, capture, older_news, stated, url, tz, b, summary,
            ),
            Verdict::Adds => adds::adds(verdict, item, older_news, stated, url, tz, b, summary),
            Verdict::Ends => end(verdict, item, capture, older_news, url, tz, b, summary),
            Verdict::Pauses => pause(verdict, item, older_news, url, b, summary),
            Verdict::Acquired => {
                acquired::acquired(verdict, item, capture, older_news, url, tz, b, summary)
            }
        }
        // The user's message reached an inferred item (it now says so), and a flag or a
        // sensitive capture raises it — a `repeats` verdict only through a link the item
        // does not carry yet.
        b.settle_reached(
            item,
            first_op,
            verdict.sensitive,
            verdict.verdict == Verdict::Repeats,
            verdict.verdict != Verdict::Unrelated,
            &mut summary.updated,
        );
        // This verdict reached the item — a second one on the same number
        // (or an `updates` entry after it) is dropped with a warning. An
        // `unrelated` verdict changes nothing, so it does not mark the item
        // touched: a duplicate new item for it still becomes the update
        //
        if verdict.verdict != Verdict::Unrelated {
            b.touched.insert(item.id);
        }
    }
    Ok(())
}

/// `repeats`: evidence, not a change. The self-patch update (the store refuses an
/// empty patch, so the dormant flag is set to itself) records the mention in the change
/// log and — because the set carries the capture — an `item_captures` row; the quick
/// pass writes the `mentions` row after the apply. Nothing goes in the receipt's
/// "updated" list: nothing about the item changed. A link the verdict carries sets on
/// the item.
fn repeat(item: &Item, url: Option<String>, b: &mut Builder) {
    b.push(ChangeOp::Update {
        id: item.id,
        patch: ItemPatch {
            dormant: Some(item.dormant),
            url: url.map(Some),
            ..ItemPatch::default()
        },
        reason: "the message repeats this item (evidence)".to_string(),
    });
}

/// `changes`: the new value, with the old one kept as a dated "earlier:" line (the deep
/// dive: never silently lost; the full history is in the change log). Older news is
/// demoted: the message's value is appended as an "(earlier, date: …)" bracket and the
/// newer value stands — and its link does not overwrite the newer item's.
/// `stated` is the newest time the item was **stated** (the same moment the date guard
/// compared): the replaced value's "earlier:" line carries that date, not the apply
/// time, so the history reads with the message's own time.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the verdict translation reads, plus the two accumulators"
)]
fn change(
    verdict: &VerdictJson,
    item: &Item,
    capture: &Capture,
    older_news: bool,
    stated: Timestamp,
    url: Option<String>,
    tz: &TimeZone,
    b: &mut Builder,
    summary: &mut Summary,
) {
    if older_news {
        let Some(note) = text(verdict.details.as_deref()) else {
            return; // nothing to keep: an older "changes" without a value.
        };
        let date = local_date(capture.input.said_at, tz);
        let mut body = item.body.trim().to_string();
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&format!("(earlier, {date}: {note})"));
        b.push(ChangeOp::Update {
            id: item.id,
            patch: ItemPatch {
                body: Some(body),
                ..ItemPatch::default()
            },
            reason: "an earlier note kept as history, the newer value stands".to_string(),
        });
        b.warnings.push(format!(
            "kept \"{}\": older news, kept as history",
            item.title
        ));
        return;
    }
    let mut patch = ItemPatch::default();
    let details = text(verdict.details.as_deref());
    if let Some(details) = &details {
        let details = crate::text::cut(details, super::BODY_CAP);
        patch.body = Some(body_with_earlier(&item.body, details, stated, tz));
    }
    if let Some(price) = text(verdict.price.as_deref()) {
        set_price(&mut patch, item, price, details.is_none(), stated, tz);
    }
    // The link the verdict carries sets on the item — with no other
    // value it is the whole change.
    if let Some(url) = url {
        patch.url = Some(Some(url));
    }
    // The thing's new status: a `changes` verdict on a
    // Thing may carry it — "I lent it to Ivan" is status `lent`, the user still has
    // it, and only a message that says the thing is gone ends it. The model's word is
    // validated against the kind's statuses; an invalid one is ignored and logged
    // (an internal filing note, never a receipt line).
    // `removed` is refused too: it is the undo/history status a change
    // sets, never one a message may set — a verdict carrying it would silently delete
    // the Thing. Who it was lent to rides in the dated line (the details), never the
    // `person` field — person resolution is out of scope here.
    if let Some(raw) = text(verdict.status.as_deref()) {
        if item.kind != ItemKind::Thing {
            tracing::info!(
                capture = %capture.id,
                item = %item.id,
                status = raw,
                "ignored a status on an item that is not a thing"
            );
        } else {
            match ItemStatus::parse(&raw) {
                Ok(status)
                    if status != ItemStatus::Removed
                        && ItemKind::Thing.statuses().contains(&status) =>
                {
                    patch.status = Some(status);
                }
                _ => {
                    tracing::info!(
                        capture = %capture.id,
                        item = %item.id,
                        status = raw,
                        "ignored a status a thing cannot have"
                    );
                }
            }
        }
    }
    if patch.is_empty() {
        return;
    }
    b.push(ChangeOp::Update {
        id: item.id,
        patch,
        reason: "the message changes it, the old value kept as a dated line".to_string(),
    });
    summary.updated.push(item.title.clone());
}

/// `ends`: closed with a dated past-tense line instead of a rewrite "as if it never
/// was". Older news cannot end a newer state: kept, with a warning.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the verdict translation reads, plus the two accumulators"
)]
fn end(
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
    // Fulfilment is the model's `acquired` verdict, never a phrase matched
    // here — an `ends` verdict closes the kind's generic end status (an intention:
    // `Dropped`). The model must send `acquired` for the fulfilled close.
    let status = map_ends(item.kind);
    let date = local_date(capture.input.said_at, tz);
    let line = match text(verdict.details.as_deref()) {
        Some(note) => format!("{note} ({date})"),
        None => format!("ended ({date})"),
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
        reason: format!("the message ends it: {line}"),
    });
    summary
        .closed
        .push(format!("{} → {}", item.title, status.as_str()));
}

/// `pauses` (Letopis-only): given up for now — strength someday plus the condition,
/// never dropped. Older news cannot pause a newer
/// state: kept, with a warning.
fn pause(
    verdict: &VerdictJson,
    item: &Item,
    older_news: bool,
    url: Option<String>,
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
    let mut patch = ItemPatch::default();
    if item.kind == ItemKind::Intention {
        patch.strength = Some(Some(Strength::Someday));
    }
    if let Some(condition) = text(verdict.details.as_deref()) {
        patch.waiting_on = Some(Some(crate::text::cut(&condition, 300)));
    }
    if let Some(url) = url {
        patch.url = Some(Some(url));
    }
    if patch.is_empty() {
        return;
    }
    b.push(ChangeOp::Update {
        id: item.id,
        patch,
        reason: "given up for now, waiting on something (pauses)".to_string(),
    });
    summary.updated.push(item.title.clone());
}

/// The status an `ends` verdict becomes for a kind: one of
/// `superseded`/`cancelled`/`done` — let go for intentions and tasks, cancelled for
/// events, superseded for decisions, done for notes, people and projects. All are
/// closed statuses: out of the default search, kept in history. A thing ends when the
/// owner no longer has it: `gone` — the generic end, not a claimed sale.
fn map_ends(kind: ItemKind) -> ItemStatus {
    match kind {
        ItemKind::Intention | ItemKind::Task => ItemStatus::Dropped,
        ItemKind::Event => ItemStatus::Cancelled,
        ItemKind::Decision => ItemStatus::Superseded,
        ItemKind::Person | ItemKind::Project | ItemKind::Note => ItemStatus::Done,
        ItemKind::Thing => ItemStatus::Gone,
    }
}

/// `details` as the new value text, followed by the dated "earlier:" lines (at most
/// [`MAX_EARLIER_LINES`]): the ones `old_body` already has plus the value this replaces.
/// The replaced value's line carries `stated` — the moment the date guard used — not the
/// apply time. Shared by `changes` and the check step's rewrite of an unchanged item.
pub(crate) fn body_with_earlier(
    old_body: &str,
    details: String,
    stated: Timestamp,
    tz: &TimeZone,
) -> String {
    let earlier = earlier_lines(old_body, &details, stated, tz);
    let mut body = details;
    for line in earlier {
        body.push('\n');
        body.push_str(&line);
    }
    body
}

/// A new price on a patch. A price-only change keeps the old price too: a dated
/// "earlier: price …" line in the body, newest last like every other earlier line. With
/// details too, the replaced body already carries the change and the old price stays in
/// the change log.
pub(super) fn set_price(
    patch: &mut ItemPatch,
    item: &Item,
    price: String,
    price_only: bool,
    stated: Timestamp,
    tz: &TimeZone,
) {
    patch.price = Some(Some(price));
    if price_only && let Some(old) = item.price.as_deref() {
        // Rebuild the body: the value text (the non-earlier lines) stands, then the
        // newest earlier lines, then the price line — each on its own line. The old body
        // already holds its earlier lines, so starting from it and appending
        // `kept_earlier` again would duplicate them, and the price line without a
        // newline would run onto the last.
        let mut lines: Vec<String> = item
            .body
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("earlier:") && !line.is_empty())
            .map(String::from)
            .collect();
        lines.extend(kept_earlier(&item.body));
        // The old price's line carries the stated time too.
        lines.push(format!("earlier: price {old} ({})", local_date(stated, tz)));
        patch.body = Some(lines.join("\n"));
    }
}

/// The existing "earlier:" lines to keep: the **newest** [`MAX_EARLIER_LINES`] − 1 of
/// them — the most recent history, never the older lines.
fn kept_earlier(body: &str) -> Vec<String> {
    let lines: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("earlier:"))
        .map(String::from)
        .collect();
    let keep = lines.len().saturating_sub(MAX_EARLIER_LINES - 1);
    lines[keep..].to_vec()
}

/// The dated "earlier:" lines a `changes` verdict keeps (the old value
/// as "earlier: … (date)", at most [`MAX_EARLIER_LINES`] in all): the earlier lines
/// already in the body (the two newest) plus the value this change replaces. The new
/// line carries `stated_at` — the newest time the item was **stated**, the moment the
/// date guard compared — not the apply time.
fn earlier_lines(
    body: &str,
    new_details: &str,
    stated_at: Timestamp,
    tz: &TimeZone,
) -> Vec<String> {
    let mut lines = kept_earlier(body);
    let old: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("earlier:") && !line.is_empty())
        .collect();
    if !old.is_empty() {
        let joined = old.join(" ");
        if joined != new_details {
            lines.push(format!("earlier: {joined} ({})", local_date(stated_at, tz)));
        }
    }
    lines.truncate(MAX_EARLIER_LINES);
    lines
}

/// A timestamp as its `YYYY-MM-DD` date **in the user's zone** (R14):
/// the dated lines carry the local date, so a message said at 00:30 Sofia on the 8th
/// is dated the 8th, not the 7th (UTC). The date guard compares moments; this only
/// formats the day the dated lines show. Shared with [`super::acquired`], which dates
/// the Thing it files the same way.
pub(super) fn local_date(at: Timestamp, tz: &TimeZone) -> Date {
    at.to_zoned_datetime(tz.clone()).date()
}
