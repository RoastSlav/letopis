//! The bullet lines of the morning message: one line per anchor
//! or recurring date, the chat message keeping every line and the ntfy push
//! leaving the `Sensitive` items out (sensitive data never leaves, and
//! ntfy may be a public server).

use super::{LINE_CAP, MAX_LINES, recurring, warranty};
use crate::focus::{Ranked, Reason};
use letopis_core::item::ItemKind;

/// One bullet line with its privacy flag: the text as it goes into the chat
/// message, and whether its item is `Sensitive` (sensitive data never
/// leaves, so the line stays off the push).
pub(crate) struct Bullet {
    /// The line as it appears in the chat message.
    pub text: String,
    /// Whether the item is `Sensitive`.
    pub private: bool,
}

/// The bullet texts, at most `cap` of them, then "…and N more" when more
/// were left out.
pub(crate) fn capped_lines(entries: &[Bullet], cap: usize) -> Vec<String> {
    let mut lines: Vec<String> = entries
        .iter()
        .take(cap)
        .map(|entry| entry.text.clone())
        .collect();
    if entries.len() > cap {
        let more = entries.len() - cap;
        lines.push(format!("…and {more} more"));
    }
    lines
}

/// The push body's lines: the bullet lines without the `Sensitive` items
/// — ntfy may be a public server and sensitive data never leaves
/// — capped like the chat message, then "+N private" when any were left out.
/// The chat message keeps every line. The Overnight section's line is added by
/// `Morning::render`.
pub(crate) fn push_lines(
    today_entries: &[Bullet],
    upcoming_entries: &[Bullet],
    warranty_entries: &[Bullet],
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut private = 0;
    let mut hidden = 0;
    // Today's bullets: the non-private ones, capped at [`MAX_LINES`].
    let today_public: Vec<&Bullet> = today_entries.iter().filter(|b| !b.private).collect();
    private += today_entries.len() - today_public.len();
    let shown = today_public.len().min(MAX_LINES);
    for bullet in &today_public[..shown] {
        lines.push(bullet.text.clone());
    }
    hidden += today_public.len() - shown;
    // The "Coming up" bullets: the non-private ones, capped at
    // [`recurring::MAX_UPCOMING`].
    let upcoming_public: Vec<&Bullet> = upcoming_entries.iter().filter(|b| !b.private).collect();
    private += upcoming_entries.len() - upcoming_public.len();
    let shown = upcoming_public.len().min(recurring::MAX_UPCOMING);
    for bullet in &upcoming_public[..shown] {
        lines.push(bullet.text.clone());
    }
    hidden += upcoming_public.len() - shown;
    // The warranty bullets: the non-private ones, capped at
    // [`warranty::MAX_LINES`].
    let warranty_public: Vec<&Bullet> = warranty_entries.iter().filter(|b| !b.private).collect();
    private += warranty_entries.len() - warranty_public.len();
    let shown = warranty_public.len().min(warranty::MAX_LINES);
    for bullet in &warranty_public[..shown] {
        lines.push(bullet.text.clone());
    }
    hidden += warranty_public.len() - shown;
    if hidden > 0 {
        lines.push(format!("…and {hidden} more"));
    }
    if private > 0 {
        lines.push(format!("+{private} private"));
    }
    lines
}

/// One bullet line: "- title (reason)", capped at [`LINE_CAP`] characters, char-safely.
pub(super) fn line(item: &Ranked) -> String {
    let mut text = format!("- {}{}", item.item.title, suffix(item));
    if text.chars().count() > LINE_CAP {
        text = text.chars().take(LINE_CAP).collect();
    }
    text
}

/// The words that follow the title: the first reason with words to say, else the kind
/// tag for events. A due-today task or intention needs none — the header says "Today" —
/// but a time of day shows ("(at 10:00)", "(due in 2 days at 10:00)").
fn suffix(item: &Ranked) -> String {
    let time = item.item.due_time.map(crate::receipt::format_time_of_day);
    for reason in &item.reasons {
        let words = match reason {
            Reason::Overdue { days } => {
                format!(" (overdue {days} day{})", crate::text::plural_s(*days))
            }
            Reason::DueSoon { days } => match &time {
                Some(time) => format!(
                    " (due in {days} day{} at {time})",
                    crate::text::plural_s(*days)
                ),
                None => format!(" (due in {days} day{})", crate::text::plural_s(*days)),
            },
            Reason::Promised => " (promised)".to_string(),
            Reason::WaitingMet => " (waiting on met)".to_string(),
            Reason::OlderWithLink => " (from before)".to_string(),
            Reason::DueToday => time
                .as_ref()
                .map_or_else(String::new, |t| format!(" (at {t})")),
            Reason::Focus { .. } => String::new(),
        };
        if !words.is_empty() {
            return words;
        }
    }
    if item.item.kind == ItemKind::Event {
        return match &time {
            Some(time) => format!(" (at {time})"),
            None => " (event)".to_string(),
        };
    }
    String::new()
}
