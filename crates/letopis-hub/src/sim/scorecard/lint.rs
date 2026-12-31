//! The text lint over the scorecard's outbound messages: internal numbers, a
//! doubled `??`, the same text sent twice within a minute.

use jiff::Timestamp;
use serde::Serialize;

use crate::recording_chat::{Event, Kind};

use super::event_time;

/// The same text within this many seconds counts as sent twice.
const DUPLICATE_WINDOW_SECS: i64 = 60;

/// One text-lint hit over an outbound message.
#[derive(Debug, Serialize)]
pub struct LintHit {
    /// What the lint found.
    pub kind: &'static str,
    /// The message's number.
    pub message: u64,
    /// The hit's detail.
    pub detail: String,
}

/// The text lint over every outbound text: internal numbers, a doubled `??`, the
/// same text sent twice within a minute.
pub(super) fn lint_events(events: &[Event]) -> Vec<LintHit> {
    let mut hits = Vec::new();
    // The outbound texts so far, for the duplicate check: (time, text).
    let mut sent: Vec<(Timestamp, String)> = Vec::new();
    for event in events {
        let message = match event.kind {
            Kind::Edit => event
                .target
                .as_deref()
                .and_then(|t| t.parse().ok())
                .unwrap_or(event.n),
            Kind::Send | Kind::Respond => event.n,
            _ => continue,
        };
        if event.text.is_empty() {
            continue;
        }
        if let Some(number) = internal_number(&event.text) {
            hits.push(LintHit {
                kind: "internal number",
                message,
                detail: number,
            });
        }
        if event.text.contains("??") {
            hits.push(LintHit {
                kind: "doubled ??",
                message,
                detail: "??".to_string(),
            });
        }
        if matches!(event.kind, Kind::Send | Kind::Respond) {
            let Some(at) = event_time(event) else {
                continue;
            };
            let duplicate = sent.iter().any(|(when, text)| {
                *text == event.text && at.as_second() - when.as_second() < DUPLICATE_WINDOW_SECS
            });
            if duplicate {
                hits.push(LintHit {
                    kind: "same text twice",
                    message,
                    detail: event.text.clone(),
                });
            }
            sent.push((at, event.text.clone()));
        }
    }
    hits
}

/// The first internal number in `text`, case-insensitive: "item <digits>",
/// "[<digits>]" or a hyphenated UUID.
fn internal_number(text: &str) -> Option<String> {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i..].starts_with(&['i', 't', 'e', 'm'][..]) {
            let mut j = i + 4;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let mut k = j;
            while k < chars.len() && chars[k].is_ascii_digit() {
                k += 1;
            }
            if k > j {
                return Some(chars[j..k].iter().collect());
            }
        }
        if chars[i] == '[' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            let has_digit = j > i + 1;
            while has_digit && j < chars.len() {
                let mut k = j;
                while k < chars.len() && chars[k] == ' ' {
                    k += 1;
                }
                if k < chars.len() && chars[k] == ',' {
                    k += 1;
                    while k < chars.len() && chars[k] == ' ' {
                        k += 1;
                    }
                    let start = k;
                    while k < chars.len() && chars[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > start {
                        j = k;
                        continue;
                    }
                }
                break;
            }
            if has_digit && j < chars.len() && chars[j] == ']' {
                return Some(chars[i + 1..j].iter().collect());
            }
        }
        if chars[i].is_ascii_hexdigit() {
            let len = uuid_len(&chars, i);
            if len > 0 {
                return Some(chars[i..i + len].iter().collect());
            }
        }
        i += 1;
    }
    None
}

/// The length of a hyphenated UUID at `chars[i]`: 36 when the eight groups and
/// their dashes stand and no hex or dash follows. 0 otherwise.
fn uuid_len(chars: &[char], i: usize) -> usize {
    let groups = [8usize, 4, 4, 4, 12];
    let mut pos = i;
    for (group, &len) in groups.iter().enumerate() {
        if pos + len > chars.len() {
            return 0;
        }
        if !chars[pos..pos + len].iter().all(|c| c.is_ascii_hexdigit()) {
            return 0;
        }
        pos += len;
        if group + 1 < groups.len() {
            if pos >= chars.len() || chars[pos] != '-' {
                return 0;
            }
            pos += 1;
        }
    }
    if pos < chars.len() && (chars[pos].is_ascii_hexdigit() || chars[pos] == '-') {
        return 0;
    }
    36
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording_chat::{Event, Kind};

    fn internal_number_hit(text: &str) -> Option<String> {
        let event = Event {
            n: 1,
            at: "2026-12-13T08:05:00+00:00".to_string(),
            kind: Kind::Send,
            channel: None,
            target: None,
            text: text.to_string(),
            buttons: vec![],
            edits: 0,
            emoji: None,
            interaction: None,
        };
        lint_events(&[event])
            .into_iter()
            .find(|h| h.kind == "internal number")
            .map(|h| h.detail)
    }

    #[test]
    fn internal_number_flags_real_edited_receipt_reason() {
        let text = "checked: ~ \"Christmas tree stand\": Same tree-stand purchase as updated item 3.\nchecked: ~ \"Ivan\": Same person as updated brother item 3";
        assert_eq!(internal_number_hit(text).as_deref(), Some("3"));
    }

    #[test]
    fn internal_number_still_catches_item_number() {
        assert_eq!(internal_number_hit("Item 6 lists …").as_deref(), Some("6"));
    }

    #[test]
    fn internal_number_catches_bracketed_number_list() {
        assert_eq!(
            internal_number_hit("see [1, 2, 3]").as_deref(),
            Some("1, 2, 3")
        );
        assert_eq!(internal_number_hit("ok [1,2]").as_deref(), Some("1,2"));
    }
}
