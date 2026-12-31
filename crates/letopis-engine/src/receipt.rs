//! Receipts: what one filing saved, changed or closed, in a few plain lines, with
//! an Undo button. Pure formatting: the capture, the filing outcome and the created items
//! in, a message out.

use crate::filing::Intent;
use crate::layout::{bold, quote, small};
use crate::nudge::{self, Nudge};
use crate::quick_pass::FilingOutcome;
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::Capture;
use letopis_core::change::UndoTarget;
use letopis_core::chat::{Button, ButtonAction, ChannelRef, Outbound};
use letopis_core::item::ItemKind;

/// Marks an item this filing made sensitive, after its title on a receipt line.
const LOCK: &str = " 🔒";
/// The transcript is quoted up to this many characters, cut at a word. About a minute of
/// speech is 600 characters, so most voice notes show whole; the cap keeps a long
/// monologue from pushing the filed lines off the screen (Discord's limit is 2000).
const HEARD_CAP: usize = 600;
/// The most warning lines a receipt shows.
const MAX_WARNINGS: usize = 3;
/// A warning is cut to this many characters.
const WARNING_CAP: usize = 200;
/// A "waiting met" line is cut to this many characters (short chat status lines, R13).
const WAITING_LINE_CAP: usize = 200;
/// A capture filed more than this after it was said gets a "from earlier" line.
const LATE: SignedDuration = SignedDuration::from_mins(2);
/// Abbreviated weekday names, Monday first (jiff's `to_monday_zero_offset` order).
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/// Abbreviated month names, January first.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// One created item as the receipt shows it: kind and title, plus the details that fit on
/// one line — the due date and the titles of the person and project it points at. The
/// process step resolves these from the applied run; the receipt itself stays pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedNote {
    /// What the item is.
    pub kind: ItemKind,
    /// Its title.
    pub title: String,
    /// When it is due or happens, when it has one.
    pub due: Option<Date>,
    /// The time of day it is due or happens, when the message gave one.
    pub due_time: Option<Time>,
    /// Who it is for or about, by title, when it points at one.
    pub person: Option<String>,
    /// Which project it belongs to, by title, when it points at one.
    pub project: Option<String>,
    /// The filing raised this item above the capture's own level; the line gets a lock.
    pub sensitive: bool,
}

impl CreatedNote {
    /// A note for a created item with no due date, person or project.
    pub fn new(kind: ItemKind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            due: None,
            due_time: None,
            person: None,
            project: None,
            sensitive: false,
        }
    }
}

/// The transcript as a quote block — its first [`HEARD_CAP`] characters, cut at a word
/// with `…` — when the capture has a transcript, `None` otherwise. The receipt
/// leads with it; an answer ends with it when no receipt carried it,
/// so the user sees what Bayun heard without reading two messages for it.
#[must_use]
pub fn heard_line(capture: &Capture) -> Option<String> {
    let transcript = capture.enrichment.transcript.as_ref()?;
    (!transcript.trim().is_empty()).then(|| quote(transcript, HEARD_CAP))
}

/// The receipt for one filing: the lines below joined, or empty when the filing has
/// nothing to say. Lines, in order:
///
/// 1. the transcript as a quote block for a voice capture with a transcript (up to
///    [`HEARD_CAP`] characters, cut at a word), then a blank line;
/// 2. `from earlier (HH:MM)` when the capture was filed more than 2 minutes after it was
///    said, the time in `tz`;
/// 3. one `+ <kind> **<title>**` line per created item, with `· <due>`, `· for <person>`
///    and `· in <project>` when set, and a lock after an item the filing made sensitive;
/// 4. `~ updated **<title>**` (with a lock when the filing raised it) and `✓ closed **<title>**` for what the filing changed;
/// 5. `↺ **<title>** was waiting on <condition> — still want it?` for each waiting item
///    whose condition the message met, cut to [`WAITING_LINE_CAP`] characters;
/// 6. `-# learned: <preference>` and `-# fixed word: <heard> → <right>` as small text,
///    with the number of places fixed when the filing applied it;
/// 7. `⚠ <warning>` for up to [`MAX_WARNINGS`] of the filing's warnings (a link the
///    model was not shown, …), each cut to [`WARNING_CAP`] characters.
#[must_use]
pub fn receipt_text(
    capture: &Capture,
    outcome: &FilingOutcome,
    created: &[CreatedNote],
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if now - capture.input.said_at > LATE {
        let said = capture.input.said_at.to_zoned_datetime(tz.clone());
        lines.push(format!("from earlier ({})", said.strftime("%H:%M")));
    }
    for note in created {
        let mut line = format!("+ {} {}", note.kind.as_str(), bold(&note.title));
        if let Some(due) = note.due {
            line.push_str(&format!(" · {}", format_due_at(due, note.due_time)));
        }
        if let Some(person) = &note.person {
            line.push_str(&format!(" · for {person}"));
        }
        if let Some(project) = &note.project {
            line.push_str(&format!(" · in {project}"));
        }
        if note.sensitive {
            line.push_str(LOCK);
        }
        lines.push(line);
    }
    for title in &outcome.summary.updated {
        let lock = if outcome.summary.raised.contains(title) {
            LOCK
        } else {
            ""
        };
        lines.push(format!("~ updated {}{lock}", bold(title)));
    }
    for closed in &outcome.summary.closed {
        // The summary stores closures as "title → status"; the receipt shows the title.
        let title = closed.split(" → ").next().unwrap_or(closed);
        lines.push(format!("✓ closed {}", bold(title)));
    }
    for met in &outcome.summary.met {
        // the condition came back; ask whether the item is still wanted.
        let line = format!(
            "↺ {} was waiting on {} — still want it?",
            bold(&met.title),
            met.waiting_on
        );
        lines.push(line.chars().take(WAITING_LINE_CAP).collect());
    }
    for text in &outcome.learned {
        lines.push(small(&format!("learned: {text}")));
    }
    for (heard, right) in &outcome.word_fixes {
        let mut line = format!("fixed word: {heard} → {right}");
        let places = outcome
            .word_fix_counts
            .iter()
            .find(|(h, r, _)| h == heard && r == right)
            .map(|(_, _, n)| *n)
            .filter(|n| *n > 0);
        if let Some(n) = places {
            line.push_str(&format!(
                " ({n} {})",
                if n == 1 { "place" } else { "places" }
            ));
        }
        lines.push(small(&line));
    }
    // The filing's warnings: data the user should see, cut and
    // capped so a long URL never turns the receipt into a wall of text.
    for warning in outcome.summary.warnings.iter().take(MAX_WARNINGS) {
        let warning = warning.trim();
        if warning.is_empty() {
            continue;
        }
        lines.push(format!(
            "⚠ {}",
            warning.chars().take(WARNING_CAP).collect::<String>()
        ));
    }
    // A capture/statement (or Both) that filed nothing: say so plainly.
    // Chitchat keeps its conversational answer instead.
    if !has_filing_changes(outcome)
        && matches!(outcome.summary.intent, Intent::Capture | Intent::Both)
    {
        lines.push("nothing filed".to_string());
    }
    let body = lines.join("\n");
    match heard_line(capture) {
        Some(heard) if body.is_empty() => heard,
        Some(heard) => format!("{heard}\n\n{body}"),
        None => body,
    }
}

/// The receipt for one filing, with the optional nudge line at the end: everything
/// [`receipt_text`] builds, plus — when `nudge` is set — the `↪ Related, from <year>: …`
/// line, cut char-safely to [`nudge::LINE_CAP`] characters.
#[must_use]
pub fn receipt_text_with_nudge(
    capture: &Capture,
    outcome: &FilingOutcome,
    created: &[CreatedNote],
    nudge: Option<&Nudge>,
    now: Timestamp,
    tz: &TimeZone,
) -> String {
    let mut text = receipt_text(capture, outcome, created, now, tz);
    let Some(nudge) = nudge else {
        return text;
    };
    if text.is_empty() {
        nudge::nudge_line(nudge)
    } else {
        text.push('\n');
        text.push_str(&nudge::nudge_line(nudge));
        text
    }
}

/// The receipt as a message to the capture's channel, with an Undo button when a run was
/// applied, and the nudge's Wake and Background buttons when `nudge` is set;
/// `None` when there is no channel (CLI captures print [`receipt_text`] instead) or the
/// filing changed nothing for a question (a nudge for those rides on the answer).
/// A non-question that filed nothing still gets a "nothing filed" receipt.
#[must_use]
pub fn receipt_with_nudge(
    capture: &Capture,
    outcome: &FilingOutcome,
    created: &[CreatedNote],
    nudge: Option<&Nudge>,
    now: Timestamp,
    tz: &TimeZone,
) -> Option<Outbound> {
    let channel = capture.reply_channel()?;
    let nothing_filed = !has_filing_changes(outcome);
    let question_only = matches!(outcome.summary.intent, Intent::Question);
    let chitchat_nothing = nothing_filed && matches!(outcome.summary.intent, Intent::Chitchat);
    if (nothing_filed && question_only) || chitchat_nothing {
        return None;
    }
    let text = receipt_text_with_nudge(capture, outcome, created, nudge, now, tz);
    if text.is_empty() {
        return None;
    }
    let mut outbound = Outbound::text(ChannelRef(channel.to_string()), text);
    if let Some(run) = &outcome.run {
        outbound.buttons.push(Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(run.run)),
        });
    }
    if let Some(nudge) = nudge {
        outbound.buttons.extend(nudge::nudge_buttons(nudge));
    }
    Some(outbound)
}

/// The receipt as a message to the capture's channel, with an Undo button when a run was
/// applied; `None` when there is no channel (CLI captures print [`receipt_text`] instead)
/// or the filing changed nothing (chitchat and questions have no receipt).
#[must_use]
pub fn receipt(
    capture: &Capture,
    outcome: &FilingOutcome,
    created: &[CreatedNote],
    now: Timestamp,
    tz: &TimeZone,
) -> Option<Outbound> {
    receipt_with_nudge(capture, outcome, created, None, now, tz)
}

/// Whether the filing changed anything a receipt could say about.
fn has_filing_changes(outcome: &FilingOutcome) -> bool {
    outcome.run.is_some()
        || !outcome.learned.is_empty()
        || !outcome.word_fixes.is_empty()
        || !outcome.summary.warnings.is_empty()
}

/// The due date as "Fri 11 Dec": weekday, day and month.
pub(crate) fn format_due(due: Date) -> String {
    let weekday = WEEKDAYS[due.weekday().to_monday_zero_offset().unsigned_abs() as usize];
    let month = MONTHS[(due.month() - 1).unsigned_abs() as usize];
    format!("{weekday} {} {month}", due.day())
}

/// The due date and, when the item has one, its time of day: "Fri 11 Dec 10:00".
pub(crate) fn format_due_at(due: Date, time: Option<Time>) -> String {
    match time {
        Some(time) => format!("{} {}", format_due(due), format_time_of_day(time)),
        None => format_due(due),
    }
}

/// A wall time as "10:00" — hour and minute, 24-hour. Seconds are not shown: a
/// filing never gives them.
pub(crate) fn format_time_of_day(time: Time) -> String {
    time.strftime("%H:%M").to_string()
}
