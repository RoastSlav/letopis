//! The item page's sections: the links, the collections, the source
//! captures and the change history — the parts of [`super::item`] that render
//! the item's relations and its past. Every text is maud-interpolated; the
//! capture's raw text is a text node in a `<pre>`, never markup. A hidden
//! section (empty, or the only content the sensitivity rule leaves) renders
//! nothing at all.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::ChangeRecord;
use letopis_core::collection::Collection;
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::Item;
use letopis_core::ports::LinkInfo;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::pages::item::enum_text;
use crate::pages::sens::{self, HIDDEN};
use crate::session_mw::Current;

/// The most characters of one capture's raw text the page shows.
const RAW_TEXT_CHARS: usize = 1000;

/// The most characters of a history row's reason the page shows.
const REASON_CHARS: usize = 200;

/// How many history rows stand in the open page; the rest sit in the
/// `<details>` "Show all" below them, the way Home's Today cuts its list.
const HISTORY_SHOWN: usize = 10;

/// The Links section: one row per link. An outgoing link reads
/// `<relation> → <other title>`, an incoming one `<relation> ← <other title>`,
/// each title linking to the other item's page; a sensitive other item the
/// session does not show keeps its link with the [`HIDDEN`] marker in its
/// place.
pub(crate) fn links(
    link_rows: &[LinkInfo],
    self_id: ItemId,
    by_id: &HashMap<ItemId, &Item>,
    current: &Current,
) -> Markup {
    if link_rows.is_empty() {
        return Markup::default();
    }
    html! {
        h2 { "Links" }
        ul {
            @for link in link_rows {
                (link_row(link, self_id, by_id, current))
            }
        }
    }
}

/// One link's row: the relation word, the arrow — `→` when the link leaves
/// this item, `←` when it arrives — and the other item's title as a link.
fn link_row(
    link: &LinkInfo,
    self_id: ItemId,
    by_id: &HashMap<ItemId, &Item>,
    current: &Current,
) -> Markup {
    let (arrow, other) = if link.from == self_id {
        ("→", link.to)
    } else {
        ("←", link.from)
    };
    let title = other_title(other, by_id, current);
    html! {
        li { (enum_text(&link.relation)) " " (arrow) " " (title) }
    }
}

/// The other item's title as a link to its page: the title when the session
/// shows its sensitivity, the [`HIDDEN`] marker otherwise. An id the batched
/// read did not return (gone from the store between reads) also shows the
/// marker — the id itself is never content.
pub(super) fn other_title(id: ItemId, by_id: &HashMap<ItemId, &Item>, current: &Current) -> Markup {
    let title = match by_id.get(&id) {
        Some(other) if sens::shown(current, other.sensitivity) => html! { (other.title) },
        _ => html! { (HIDDEN) },
    };
    html! {
        a href=(format!("/items/{id}")) { (title) }
    }
}

/// The Collections section: the collections the item sits in, one plain-text name
/// per line. A collection whose level the session does not show keeps its line with
/// the [`HIDDEN`] marker in its place — its name can be private text.
pub(crate) fn collections(in_collections: &[Collection], current: &Current) -> Markup {
    if in_collections.is_empty() {
        return Markup::default();
    }
    html! {
        h2 { "Collections" }
        ul {
            @for collection in in_collections {
                li {
                    @if sens::shown(current, collection.sensitivity) {
                        (collection.name)
                    } @else {
                        (HIDDEN)
                    }
                }
            }
        }
    }
}

/// The Came from section: one `<details>` per source capture — its source,
/// its local said time, its import origin when there is one, and its raw text
/// cut to [`RAW_TEXT_CHARS`] in a `<pre>`. A sensitive capture the session
/// does not show keeps its `<details>` with the [`HIDDEN`] marker alone.
pub(crate) fn captures(source_captures: &[Capture], current: &Current, tz: &TimeZone) -> Markup {
    if source_captures.is_empty() {
        return Markup::default();
    }
    html! {
        h2 { "Came from" }
        @for (index, capture) in source_captures.iter().enumerate() {
            (capture_details(index, capture, current, tz))
        }
    }
}

/// One source capture's `<details>`.
fn capture_details(index: usize, capture: &Capture, current: &Current, tz: &TimeZone) -> Markup {
    html! {
        details {
            summary { (format!("capture {}", index + 1)) }
            @if !sens::shown(current, capture.input.sensitivity) {
                p { (HIDDEN) }
            } @else {
                p { "Source: " (enum_text(&capture.input.source)) }
                p { (fmt::local(capture.input.said_at, tz)) }
                @if let Some(imported_from) = &capture.input.imported_from {
                    p { (imported_from) }
                }
                pre { (fmt::cut(&capture.input.raw_text, RAW_TEXT_CHARS)) }
            }
        }
    }
}

/// The History section: the item's change rows newest first (the
/// caller has reversed the store's oldest-first order) — at most
/// [`HISTORY_SHOWN`] of them stand open, the rest in the `<details>` "Show
/// all". Each row reads "date · what · why · undone", the run as the row's
/// link text "See the change". A row whose op or before-image marks sensitive
/// hides its reason like the run page's rows do, and so does a reason that can
/// name a sensitive title the session may not see ([`sens::reason_shown`]). A collection row follows the collection's current level
/// ([`sens::collection_shown`]): a `Sensitive` collection the session
/// does not show, and one that is gone, hide the reason too.
pub(crate) fn history(
    history_rows: &[ChangeRecord],
    by_id: &HashMap<ItemId, &Item>,
    by_collection: &HashMap<CollectionId, &Collection>,
    current: &Current,
    tz: &TimeZone,
    now: Timestamp,
) -> Markup {
    if history_rows.is_empty() {
        return Markup::default();
    }
    let shown = history_rows.len().min(HISTORY_SHOWN);
    let rest = &history_rows[shown..];
    html! {
        h2 { "History" }
        ul {
            @for record in &history_rows[..shown] {
                (history_row(record, by_id, by_collection, current, tz, now))
            }
        }
        @if !rest.is_empty() {
            details {
                summary { "Show all" }
                ul {
                    @for record in rest {
                        (history_row(record, by_id, by_collection, current, tz, now))
                    }
                }
            }
        }
    }
}

/// One history row.
fn history_row(
    record: &ChangeRecord,
    by_id: &HashMap<ItemId, &Item>,
    by_collection: &HashMap<CollectionId, &Collection>,
    current: &Current,
    tz: &TimeZone,
    now: Timestamp,
) -> Markup {
    let op_json = serde_json::to_value(&record.op).unwrap_or_default();
    let marked = sens::json_marks_sensitive(&op_json)
        || record
            .before
            .as_ref()
            .is_some_and(sens::json_marks_sensitive);
    let hidden = (!current.view.show_sensitive && marked)
        || !sens::reason_shown(current, record, by_id)
        || !sens::collection_shown(current, record, by_collection);
    // An undo row stores the original op, so it says what it is instead
    // (the shared rule of): the fixed words, no
    // chain to follow.
    let op_word = labels::change_word(record);
    html! {
        li {
            (fmt::date_cell(record.at, now, tz))
            " · " (op_word)
            " · "
            @if hidden {
                (HIDDEN)
            } @else {
                (fmt::cut(record.op.reason(), REASON_CHARS))
            }
            @if record.undone_at.is_some() {
                " · undone"
            }
            " · " a href=(format!("/log/{}", record.run)) { "See the change" }
        }
    }
}
