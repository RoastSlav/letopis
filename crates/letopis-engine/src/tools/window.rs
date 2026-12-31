//! The `since`/`until` window of a `look_up` or history call: the model reads the
//! question and answers what period it is about with structured dates — ISO `YYYY-MM-DD`
//! in the user's local time zone — and this module turns them into the store's search
//! bounds. No words are read from the question here; only dates, as data.
//!
//! Validation: each date parses; `since ≤ until`; `until` and `since` not after
//! today; the span at most [`MAX_SPAN_YEARS`] years. A bad window is an error the model
//! sees (the tool call still counts) — never a silent drop.

use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde_json::Value;

/// The window a `look_up` or history call asked for, as the store's search bounds: `since`
/// inclusive, `until` exclusive — the bounds `SearchQuery` applies. Both dates come back
/// whole: `until` covers its entire day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    /// Only items stated at or after this time.
    pub(crate) since: Option<Timestamp>,
    /// Only items stated before this time.
    pub(crate) until: Option<Timestamp>,
}

/// The widest window a `look_up` call may ask for: ten years.
const MAX_SPAN_YEARS: i64 = 10;

/// Reads the optional `since`/`until` dates from the model's arguments and validates
/// them (each parses; `since ≤ until`; `until` and `since` not after today; the span at
/// most [`MAX_SPAN_YEARS`] years), then converts them to the zone's day bounds. `Ok(None)`
/// when neither is given — the search runs unfiltered.
///
/// # Errors
///
/// A message for the model when an argument is malformed or the window is impossible.
pub(crate) fn parse(args: &Value, now: Timestamp, tz: &TimeZone) -> Result<Option<Window>, String> {
    let since = date_arg(args, "since")?;
    let until = date_arg(args, "until")?;
    if since.is_none() && until.is_none() {
        return Ok(None);
    }
    // The order of the checks is the order the model can act on: the window's own
    // coherence first, then today, then the span.
    if let (Some(since), Some(until)) = (since, until) {
        if since > until {
            return Err(format!(
                "since {since} is after until {until}; the window must start on or before \
                 the day it ends"
            ));
        }
        let widest = since
            .checked_add(Span::new().years(MAX_SPAN_YEARS))
            .map_err(|_| "the window is wider than ten years".to_string())?;
        if until > widest {
            return Err(format!(
                "the window {since}..={until} is wider than ten years; ask for a shorter \
                 period"
            ));
        }
    }
    // A timestamp is always zoned; today is its date in the user's zone.
    let today = now.to_zoned_datetime(tz.clone()).date();
    if let Some(until) = until
        && until > today
    {
        return Err(format!(
            "until {until} is after today ({today}); a window cannot reach into the future"
        ));
    }
    // `since` cannot reach into the future either: the window starts on or before
    // today.
    if let Some(since) = since
        && since > today
    {
        return Err(format!(
            "since {since} is after today ({today}); a window cannot reach into the future"
        ));
    }
    // A lone `since` is bounded by today the way `until` is: the span at most ten
    // years, measured to today.
    if let (Some(since), None) = (since, until) {
        let widest = since
            .checked_add(Span::new().years(MAX_SPAN_YEARS))
            .map_err(|_| "the window is wider than ten years".to_string())?;
        if today > widest {
            return Err(format!(
                "the window {since}..={today} is wider than ten years; ask for a shorter \
                 period"
            ));
        }
    }
    let mut window = Window {
        since: None,
        until: None,
    };
    if let Some(since) = since {
        window.since = Some(day_start(since, tz)?);
    }
    if let Some(until) = until {
        // The store's `until` bound is exclusive: the start of the day after `until`, so
        // the whole `until` day is included.
        let next = until
            .checked_add(Span::new().days(1))
            .map_err(|_| format!("until {until} has no next day"))?;
        window.until = Some(day_start(next, tz)?);
    }
    Ok(Some(window))
}

/// One optional date argument: absent or null means not given; anything else must be a
/// string in the exact `YYYY-MM-DD` form. Structural checks only — digits and dashes,
/// then the date itself parses (so `2026-02-30` is refused).
fn date_arg(args: &Value, name: &str) -> Result<Option<jiff::civil::Date>, String> {
    let Some(value) = args.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("\"{name}\" must be a string like \"2026-12-01\""))?;
    let text = text.trim();
    if !is_iso_date(text) {
        return Err(format!(
            "\"{name}\" must be a date in the form YYYY-MM-DD, got \"{text}\""
        ));
    }
    text.parse::<jiff::civil::Date>()
        .map(Some)
        .map_err(|_| format!("\"{name}\" is not a real date: \"{text}\""))
}

/// Whether `text` has the exact `YYYY-MM-DD` shape: four digits, a dash, two digits, a
/// dash, two digits. Digits only — no structural slack.
fn is_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..].iter().all(u8::is_ascii_digit)
}

/// The midnight the date starts at, in `tz` — the store's inclusive bound.
fn day_start(day: jiff::civil::Date, tz: &TimeZone) -> Result<Timestamp, String> {
    day.to_zoned_datetime(tz.clone())
        .map(|zoned| zoned.timestamp())
        .map_err(|_| {
            format!(
                "{day} does not exist in the user's time zone ({}); pick another day",
                tz.iana_name().unwrap_or("UTC")
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{Window, parse};
    use jiff::Timestamp;
    use jiff::tz::TimeZone;
    use serde_json::json;

    /// The testbed's moment: 2026-12-08 10:00 UTC, 12:00 in Sofia (UTC+2 in December).
    fn now() -> Timestamp {
        "2026-12-08T10:00:00Z".parse().unwrap()
    }

    fn tz() -> TimeZone {
        TimeZone::get("Europe/Sofia").unwrap()
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// A window with neither date given is no window at all: the search runs unfiltered.
    #[test]
    fn no_dates_means_no_window() {
        let tz = tz();
        assert_eq!(parse(&json!({}), now(), &tz).unwrap(), None);
        assert_eq!(parse(&json!({"query": "bike"}), now(), &tz).unwrap(), None);
        assert_eq!(
            parse(&json!({"since": null, "until": null}), now(), &tz).unwrap(),
            None
        );
    }

    /// Both dates: the zone's day bounds, `until` exclusive so the whole `until` day is
    /// included (Sofia is UTC+2 in December).
    #[test]
    fn both_dates_become_the_zones_day_bounds() {
        let window = parse(
            &json!({"since": "2026-12-01", "until": "2026-12-07"}),
            now(),
            &tz(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            window,
            Window {
                since: Some(ts("2026-11-30T22:00:00Z")),
                until: Some(ts("2026-12-07T22:00:00Z")),
            }
        );
    }

    /// One date alone is a valid half-open window.
    #[test]
    fn one_date_alone_is_valid() {
        let tz = tz();
        assert_eq!(
            parse(&json!({"since": "2026-12-01"}), now(), &tz).unwrap(),
            Some(Window {
                since: Some(ts("2026-11-30T22:00:00Z")),
                until: None,
            })
        );
        assert_eq!(
            parse(&json!({"until": "2026-12-07"}), now(), &tz).unwrap(),
            Some(Window {
                since: None,
                until: Some(ts("2026-12-07T22:00:00Z")),
            })
        );
    }

    /// `until` equal to today is allowed ("not after today"); the day after is refused.
    #[test]
    fn until_may_reach_today_but_not_past_it() {
        let tz = tz();
        assert!(
            parse(&json!({"until": "2026-12-08"}), now(), &tz)
                .unwrap()
                .is_some()
        );
        let err = parse(&json!({"until": "2026-12-09"}), now(), &tz).unwrap_err();
        assert!(err.contains("after today"), "{err}");
    }

    /// `since` after today is refused too — with both dates named — while
    /// `since` equal to today is accepted.
    #[test]
    fn a_since_in_the_future_is_refused() {
        let tz = tz();
        let err = parse(&json!({"since": "2026-12-09"}), now(), &tz).unwrap_err();
        assert!(
            err.contains("since 2026-12-09 is after today (2026-12-08)"),
            "{err}"
        );
        assert!(
            parse(&json!({"since": "2026-12-08"}), now(), &tz)
                .unwrap()
                .is_some(),
            "since equal to today is accepted"
        );
    }

    /// A lone `since` is bounded by today like `until` is: exactly ten years is
    /// accepted, one day more is refused, and the refusal names the window.
    #[test]
    fn a_lone_since_over_ten_years_is_refused() {
        let tz = tz();
        assert!(
            parse(&json!({"since": "2016-12-08"}), now(), &tz)
                .unwrap()
                .is_some(),
            "exactly ten years is accepted"
        );
        let err = parse(&json!({"since": "2016-12-07"}), now(), &tz).unwrap_err();
        assert!(
            err.contains("the window 2016-12-07..=2026-12-08 is wider than ten years"),
            "{err}"
        );
    }

    /// Both dates old but close together: the span is what counts, not the age —
    /// a window from two decades ago is accepted.
    #[test]
    fn an_old_window_close_together_is_accepted() {
        assert!(
            parse(
                &json!({"since": "2010-01-01", "until": "2010-01-05"}),
                now(),
                &tz()
            )
            .unwrap()
            .is_some()
        );
    }

    /// `since` after `until` is refused, with both dates named.
    #[test]
    fn since_after_until_is_refused() {
        let err = parse(
            &json!({"since": "2026-12-07", "until": "2026-12-01"}),
            now(),
            &tz(),
        )
        .unwrap_err();
        assert!(
            err.contains("since 2026-12-07 is after until 2026-12-01"),
            "{err}"
        );
    }

    /// The span is at most ten years: exactly ten is fine, eleven is refused.
    #[test]
    fn the_span_is_at_most_ten_years() {
        let tz = tz();
        assert!(
            parse(
                &json!({"since": "2016-12-08", "until": "2026-12-08"}),
                now(),
                &tz
            )
            .unwrap()
            .is_some()
        );
        let err = parse(
            &json!({"since": "2016-12-07", "until": "2026-12-08"}),
            now(),
            &tz,
        )
        .unwrap_err();
        assert!(err.contains("wider than ten years"), "{err}");
    }

    /// Only real, zero-padded `YYYY-MM-DD` dates parse — a word, a short month, an
    /// impossible day or a timestamp is an error the model sees.
    #[test]
    fn malformed_dates_are_errors() {
        let tz = tz();
        for bad in [
            "yesterday",
            "2026-12-1",
            "2026-1-01",
            "2026-13-01",
            "2026-02-30",
            "2026-12-01T00:00:00",
            "01.12.2026",
        ] {
            let err = parse(&json!({"since": bad}), now(), &tz).unwrap_err();
            assert!(err.contains("since"), "the error names the argument: {err}");
        }
        // A non-string is refused too.
        let err = parse(&json!({"since": 20261201}), now(), &tz).unwrap_err();
        assert!(err.contains("must be a string"), "{err}");
    }
}
