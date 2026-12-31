//! Formatting helpers for the web pages: the one set every page
//! formats with — local time, USD, cut text, plurals, percent-encoding. No
//! page writes its own.

use jiff::{Timestamp, ToSpan, tz::TimeZone};

/// `ts` in the user's zone as `YYYY-MM-DD HH:MM` — the way `/status` shows a
/// time.
#[must_use]
pub fn local(ts: Timestamp, tz: &TimeZone) -> String {
    ts.to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

/// A table timestamp: one non-wrapping `<time>` — the local
/// `YYYY-MM-DD HH:MM`, or `today HH:MM` / `yesterday HH:MM` when the date is
/// the user's today or yesterday (their zone, not UTC's); the full local date
/// and time ride in the `datetime` attribute, so the words cost nothing.
/// `now` comes from the clock port and is passed down.
#[must_use]
pub fn date_cell(ts: Timestamp, now: Timestamp, tz: &TimeZone) -> maud::Markup {
    let zoned = ts.to_zoned_datetime(tz.clone());
    let now_zoned = now.to_zoned_datetime(tz.clone());
    let time = zoned.strftime("%H:%M").to_string();
    let text = if zoned.date() == now_zoned.date() {
        format!("today {time}")
    } else if now_zoned.date().checked_sub(1.day()).ok() == Some(zoned.date()) {
        format!("yesterday {time}")
    } else {
        let date = zoned.strftime("%Y-%m-%d").to_string();
        format!("{date} {time}")
    };
    let datetime = zoned.strftime("%Y-%m-%dT%H:%M").to_string();
    maud::html! {
        time datetime=(datetime) { (text) }
    }
}

/// `micro_usd` as `$X.YY`: cents rounded half up, integer arithmetic only —
/// never a float.
#[must_use]
pub fn usd(micro_usd: u64) -> String {
    let cents = micro_usd.saturating_add(5_000) / 10_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// `text` cut to at most `max_chars` characters: newlines and tabs become
/// single spaces, and a cut text ends with `…`.
#[must_use]
pub fn cut(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut head: String = collapsed.chars().take(max_chars).collect();
    head.push('…');
    head
}

/// The `one` form for `n == 1`, the `many` form otherwise.
#[must_use]
pub fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        one.to_string()
    } else {
        many.to_string()
    }
}

/// A period as people say it: whole hours and days read as the
/// unit — "every hour", "every day" — the rest stay in minutes: "every 90
/// minutes".
#[must_use]
pub fn every(minutes: u32) -> String {
    match minutes {
        0 | 1 => "every minute".to_string(),
        60 => "every hour".to_string(),
        1_440 => "every day".to_string(),
        minutes if minutes.is_multiple_of(1_440) => {
            format!("every {} days", minutes / 1_440)
        }
        minutes if minutes.is_multiple_of(60) => {
            format!("every {} hours", minutes / 60)
        }
        _ => format!("every {minutes} minutes"),
    }
}

/// `n` with thousands separators — `1234567` reads `1,234,567`.
#[must_use]
pub fn thousands(n: u64) -> String {
    let text = n.to_string();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + text.len() / 3);
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 && (bytes.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(*byte as char);
    }
    out
}

/// Percent-encoding for a query value: every byte outside the unreserved set
/// (`A-Za-z0-9-._~`) becomes `%XX` in upper hex. The `?topic=` links are built
/// with this.
#[must_use]
pub fn pct(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn usd_rounds_half_up_to_cents() {
        assert_eq!(usd(0), "$0.00");
        assert_eq!(usd(1_234_567), "$1.23");
        assert_eq!(usd(1_235_000), "$1.24");
        assert_eq!(usd(999_999_999), "$1000.00");
    }

    #[test]
    fn cut_collapses_whitespace_and_marks_the_cut() {
        assert_eq!(cut("a\nb\tc", 5), "a b c");
        assert_eq!(cut("abcdef", 4), "abcd…");
        assert_eq!(cut("ab", 5), "ab");
    }

    #[test]
    fn plural_picks_the_form() {
        assert_eq!(
            plural(1, "unpriced call", "unpriced calls"),
            "unpriced call"
        );
        assert_eq!(
            plural(0, "unpriced call", "unpriced calls"),
            "unpriced calls"
        );
        assert_eq!(
            plural(2, "unpriced call", "unpriced calls"),
            "unpriced calls"
        );
    }

    /// periods read as people say them — whole hours and days as
    /// the unit, the rest in minutes.
    #[test]
    fn periods_read_as_people_say_them() {
        assert_eq!(every(1), "every minute");
        assert_eq!(every(60), "every hour");
        assert_eq!(every(90), "every 90 minutes");
        assert_eq!(every(360), "every 6 hours");
        assert_eq!(every(1_440), "every day");
        assert_eq!(every(2_880), "every 2 days");
    }

    /// The thousands separator reads in threes, from the right.
    #[test]
    fn thousands_separates_by_threes() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234), "1,234");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn pct_encodes_everything_but_unreserved_bytes() {
        assert_eq!(pct("a b&é"), "a%20b%26%C3%A9");
        assert_eq!(pct("aA0-._~"), "aA0-._~");
        assert_eq!(pct("/x?y=z"), "%2Fx%3Fy%3Dz");
    }

    #[test]
    fn local_formats_in_the_given_zone() {
        let ts = Timestamp::from_str("2026-01-15T10:00:00Z").unwrap();
        // Sofia in January is UTC+2.
        let sofia = TimeZone::get("Europe/Sofia").unwrap();
        assert_eq!(local(ts, &sofia), "2026-01-15 12:00");
        assert_eq!(local(ts, &TimeZone::UTC), "2026-01-15 10:00");
    }

    /// today and yesterday follow the user's zone, not UTC's — a time
    /// after midnight in Sofia is the user's today while UTC is still a day
    /// behind; the full local date and time ride in `datetime` alone.
    #[test]
    fn today_and_yesterday_follow_the_owners_zone() {
        let sofia = TimeZone::get("Europe/Sofia").unwrap();
        // The clock reads 2026-12-08T10:00Z: 12:00 in Sofia, the 8th there.
        let now = Timestamp::from_str("2026-12-08T10:00:00Z").unwrap();
        // 23:30 UTC on the 7th is 01:30 in Sofia on the 8th: today there.
        let after_midnight = Timestamp::from_str("2026-12-07T23:30:00Z").unwrap();
        assert_eq!(
            date_cell(after_midnight, now, &sofia).into_string(),
            "<time datetime=\"2026-12-08T01:30\">today 01:30</time>"
        );
        // The user's yesterday: the words, the full date kept in `datetime`.
        let before = Timestamp::from_str("2026-12-07T10:30:00Z").unwrap();
        assert_eq!(
            date_cell(before, now, &sofia).into_string(),
            "<time datetime=\"2026-12-07T12:30\">yesterday 12:30</time>"
        );
        // An older date reads in full.
        let older = Timestamp::from_str("2026-12-01T10:00:00Z").unwrap();
        assert_eq!(
            date_cell(older, now, &sofia).into_string(),
            "<time datetime=\"2026-12-01T12:00\">2026-12-01 12:00</time>"
        );
        // A `now` late on the 7th in UTC but already the 8th in Sofia: the
        // owner's day leads, the UTC day does not — 01:30 local on the 8th is
        // today, 12:30 local on the 7th is yesterday.
        let late_now = Timestamp::from_str("2026-12-07T23:00:00Z").unwrap();
        assert_eq!(
            date_cell(
                Timestamp::from_str("2026-12-07T23:30:00Z").unwrap(),
                late_now,
                &sofia
            )
            .into_string(),
            "<time datetime=\"2026-12-08T01:30\">today 01:30</time>"
        );
        assert_eq!(
            date_cell(
                Timestamp::from_str("2026-12-07T10:30:00Z").unwrap(),
                late_now,
                &sofia
            )
            .into_string(),
            "<time datetime=\"2026-12-07T12:30\">yesterday 12:30</time>"
        );
    }
}
