//! What one review card says: a self-contained line about the item and one line of
//! why, each capped and char-safe, with the three answer buttons under it. A focus reason
//! says what the user did and when: "you said this on Tue".

use super::Card;
use crate::focus::{FocusSource, Ranked, Reason};
use crate::layout::{bold, escape};
use crate::receipt::format_due;
use jiff::civil::Date;
use letopis_core::attention::AskSurface;
use letopis_core::chat::{Button, ButtonAction, CardAction};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;
use std::collections::BTreeMap;

/// Longest one card line may be: short chat status lines are capped at 200 characters (R13).
pub(crate) const LINE_CAP: usize = 200;
/// The weekday abbreviations, Monday first — the day words of a focus reason.
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The card for one ranked item: the self-contained line, the why line, and the buttons.
pub(crate) fn card(ranked: &Ranked, titles: &BTreeMap<ItemId, String>, today: Date) -> Card {
    let item = &ranked.item;
    let why = why(ranked, today);
    Card {
        item: item.id,
        text: format!("{}\n{why}", context_line(item, titles)),
        heading: heading(item, titles, false),
        why,
        buttons: buttons(item.id),
        surface: AskSurface::Review,
    }
}

/// The self-contained line: `"title" — kind · project: Teeth · due Mon 8 Dec`, each part
/// only when the item has one, capped at [`LINE_CAP`].
fn context_line(item: &Item, titles: &BTreeMap<ItemId, String>) -> String {
    let mut line = format!("\"{}\" — {}", item.title, item.kind.as_str());
    if let Some(project) = item.project
        && let Some(title) = titles.get(&project)
    {
        line.push_str(&format!(" · project: {title}"));
    }
    if let Some(person) = item.person
        && let Some(title) = titles.get(&person)
    {
        line.push_str(&format!(" · for {title}"));
    }
    if let Some(due) = item.due {
        line.push_str(&format!(" · due {}", format_due(due)));
    }
    // The card carries its source — the item's link, when it has one —
    // so a question about it can be answered later without the context.
    if let Some(url) = &item.url {
        line.push_str(&format!(" · {url}"));
    }
    cap(&line)
}

/// The longest the title part of an entry in the one evening message may be.
pub(super) const TITLE_CAP: usize = 60;
/// The longest the rest of an entry's first line (kind, project, due, link) may be.
pub(super) const DETAIL_CAP: usize = 90;
/// The longest an entry's small why line may be.
pub(super) const WHY_CAP: usize = 100;

/// An entry's first line in the one evening message, without its number:
/// `**Title** — kind · Project · for Person · due Mon 8 Dec · link`, each part only when
/// the item has one. An event shows its time of day instead of the project and person.
pub(crate) fn heading(item: &Item, titles: &BTreeMap<ItemId, String>, event: bool) -> String {
    let mut details = item.kind.as_str().to_string();
    if !event {
        for linked in [item.project, item.person].into_iter().flatten() {
            if let Some(title) = titles.get(&linked) {
                let prefix = if Some(linked) == item.person && item.project != Some(linked) {
                    "for "
                } else {
                    ""
                };
                details.push_str(&format!(" · {prefix}{}", escape(title)));
            }
        }
    }
    if let Some(due) = item.due {
        if event {
            details.push_str(&format!(" · {}", format_due(due)));
            if let Some(time) = &item.due_time {
                details.push_str(&format!(" {}", crate::receipt::format_time_of_day(*time)));
            }
        } else {
            details.push_str(&format!(" · due {}", format_due(due)));
        }
    }
    if let Some(url) = &item.url {
        details.push_str(&format!(" · {url}"));
    }
    format!(
        "{} — {}",
        bold(&crate::text::cut(&item.title, TITLE_CAP)),
        crate::text::cut(&details, DETAIL_CAP)
    )
}

/// One line of why the item is on the review: the first reason with words — an own touch
/// says what the user did and when, the real reasons say their own.
pub(super) fn why(ranked: &Ranked, today: Date) -> String {
    for reason in &ranked.reasons {
        let words = phrase(reason, today);
        if !words.is_empty() {
            return cap(&words);
        }
    }
    cap("it is still open")
}

/// The words for one reason, in plain speech. A reason that no longer reaches a card (a
/// project, person or topic touch, an older link) has none.
fn phrase(reason: &Reason, today: Date) -> String {
    match reason {
        Reason::DueToday => "due today".to_string(),
        Reason::Overdue { days } => {
            format!("overdue by {days} day{}", crate::text::plural_s(*days))
        }
        Reason::DueSoon { days } => format!("due in {days} day{}", crate::text::plural_s(*days)),
        Reason::Promised => "you promised this".to_string(),
        Reason::WaitingMet => "what it waited on has come true".to_string(),
        Reason::Focus {
            source: FocusSource::Item,
            day,
        } => format!("you said this{}", day_phrase(*day, today)),
        Reason::Focus { .. } | Reason::OlderWithLink => String::new(),
    }
}

/// When a touch happened, in the card's words: " today", " yesterday", " on Tue"
/// within the last six days, or " on Tue 1 Dec" when older — a bare weekday that far
/// back could read as today.
fn day_phrase(day: Date, today: Date) -> String {
    let days_ago = (today - day).get_days();
    if day == today {
        " today".to_string()
    } else if days_ago == 1 {
        " yesterday".to_string()
    } else if days_ago > 6 {
        format!(" on {}", format_due(day))
    } else {
        let weekday = WEEKDAYS[day.weekday().to_monday_zero_offset().unsigned_abs() as usize];
        format!(" on {weekday}")
    }
}

/// The three answer buttons every card carries: Done, Not now, Not doing it.
pub(super) fn buttons(item: ItemId) -> Vec<Button> {
    [
        ("Done", CardAction::Done),
        ("Not now", CardAction::NotNow),
        ("Not doing it", CardAction::Drop),
    ]
    .into_iter()
    .map(|(label, action)| Button {
        label: label.to_string(),
        action: ButtonAction::Card { item, action },
    })
    .collect()
}

/// The first [`LINE_CAP`] characters of `text`, char-safely (R13).
pub(crate) fn cap(text: &str) -> String {
    crate::text::cut(text, LINE_CAP)
}

/// The gentle fade's question and its two buttons (nothing changes on its own).
pub(crate) fn fade_question(item: ItemId) -> super::CardReply {
    super::CardReply {
        text: "Move this to someday, or drop it?".to_string(),
        buttons: vec![
            Button {
                label: "Move to someday".to_string(),
                action: ButtonAction::Card {
                    item,
                    action: CardAction::Someday,
                },
            },
            Button {
                label: "Drop it".to_string(),
                action: ButtonAction::Card {
                    item,
                    action: CardAction::Drop,
                },
            },
        ],
    }
}

/// The past-event review card: one line of context and "it was on <day>",
/// with Happened / Didn't happen / Moved. The time shows when the event had one.
pub(crate) fn event_card(item: &Item) -> Card {
    let why = event_reason(item);
    Card {
        item: item.id,
        text: format!("{}\n{why}", event_context_line(item)),
        heading: heading(item, &BTreeMap::new(), true),
        why,
        buttons: event_buttons(item.id),
        surface: AskSurface::Event,
    }
}

fn event_context_line(item: &Item) -> String {
    let mut line = format!("\"{}\" — {}", item.title, item.kind.as_str());
    if let Some(due) = item.due {
        match &item.due_time {
            Some(time) => line.push_str(&format!(
                " · {} {}",
                format_due(due),
                crate::receipt::format_time_of_day(*time)
            )),
            None => line.push_str(&format!(" · {}", format_due(due))),
        }
    }
    if let Some(url) = &item.url {
        line.push_str(&format!(" · {url}"));
    }
    cap(&line)
}

pub(super) fn event_reason(item: &Item) -> String {
    let when = item
        .due
        .map(|due| match &item.due_time {
            Some(time) => format!(
                "{} {}",
                format_due(due),
                crate::receipt::format_time_of_day(*time)
            ),
            None => format_due(due),
        })
        .unwrap_or_else(|| "that day".to_string());
    cap(&format!("it was on {when}"))
}

pub(super) fn event_buttons(item: ItemId) -> Vec<Button> {
    [
        ("It happened", CardAction::Happened),
        ("Didn't happen", CardAction::DidNotHappen),
        ("Moved", CardAction::Moved),
    ]
    .into_iter()
    .map(|(label, action)| Button {
        label: label.to_string(),
        action: ButtonAction::Card { item, action },
    })
    .collect()
}
