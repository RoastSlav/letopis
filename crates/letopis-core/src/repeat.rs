//! Dates that come back: an item's recurrence — a birthday every year, a
//! renewal every March — as data the filing model reads into structured fields and
//! the code computes with.
//!
//! The item keeps its anchor date (`due`, its first or next occurrence); the next
//! occurrence is always computed here, never by the model and never stored, and a
//! past occurrence never makes the item done. The rules are structural (yearly,
//! monthly, every N days/weeks/months, an optional end); *which* date is a birthday,
//! a name day or a renewal is the model's reading of the message — there is no list
//! of occasions, months or holidays in this code.
//!
//! Dates are civil dates: the arithmetic never touches a time zone, so a DST
//! changeover cannot move an occurrence (DST-free).

use crate::error::DomainError;
use jiff::Span;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// The lead time an item gets when the model names none: how many days ahead the
/// morning message lists it. The prompt's guidance to the model (a person's day
/// about 14 days, a renewal about 30) is not in the code; one number stands in
/// when the model said nothing, and the code never sorts items into categories to
/// pick a different one.
pub const DEFAULT_LEAD_DAYS: u16 = 14;
/// The longest lead time, in days: a year ahead is the most notice a morning line
/// can usefully give.
pub const MAX_LEAD_DAYS: u16 = 365;

/// How often an item's date comes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Repeat {
    /// The cycle.
    pub rule: RepeatRule,
    /// The last occurrence, the recurrence's end; `None` never ends. An occurrence
    /// on the end date itself still counts.
    #[serde(default)]
    pub end: Option<Date>,
    /// How many days ahead the morning message lists the item; `None` means
    /// [`DEFAULT_LEAD_DAYS`]. The model sets it when the user says ("remind me a
    /// month before" → 30).
    #[serde(default)]
    pub lead_days: Option<u16>,
}

/// The cycle itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatRule {
    /// The anchor's month and day every year; Feb 29 lands on Feb 28 in
    /// non-leap years.
    Yearly,
    /// The anchor's day every month, clamped to the month's last day (day 31
    /// lands on Feb 28 in a non-leap year).
    Monthly,
    /// Every `n` `unit`s from the anchor, the month and day clamped as above.
    Every {
        /// What the steps count in.
        unit: RepeatUnit,
        /// How many of them per step, at least 1.
        n: u16,
    },
}

/// What an every-N cycle counts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatUnit {
    /// Days.
    Days,
    /// Weeks.
    Weeks,
    /// Months, the anchor's day clamped to the month's last day.
    Months,
}

impl Repeat {
    /// Checks what can be checked without an item: the every-N count is at least
    /// 1 and a lead time, when named, is within [`MAX_LEAD_DAYS`].
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] when the rule counts by 0 or the lead is over the
    /// cap.
    pub fn validate(&self) -> Result<(), DomainError> {
        if let RepeatRule::Every { n, .. } = self.rule
            && n == 0
        {
            return Err(DomainError::invalid(
                "repeat",
                "an every-N repeat counts by at least 1",
            ));
        }
        if let Some(lead) = self.lead_days
            && lead > MAX_LEAD_DAYS
        {
            return Err(DomainError::invalid(
                "repeat",
                format!("the lead time is over {MAX_LEAD_DAYS} days"),
            ));
        }
        Ok(())
    }

    /// The lead time in days: the named one, else [`DEFAULT_LEAD_DAYS`].
    #[must_use]
    pub fn lead_days(&self) -> u16 {
        self.lead_days.unwrap_or(DEFAULT_LEAD_DAYS)
    }

    /// Whether the date comes back on `date`, given the anchor. Dates before the
    /// anchor and after the end never occur.
    #[must_use]
    pub fn occurs_on(&self, anchor: Date, date: Date) -> bool {
        if date < anchor {
            return false;
        }
        if let Some(end) = self.end
            && date > end
        {
            return false;
        }
        match self.rule {
            RepeatRule::Yearly => {
                clamp_day(
                    i32::from(date.year()),
                    i32::from(anchor.month()),
                    i32::from(anchor.day()),
                ) == Some(date)
            }
            RepeatRule::Monthly => {
                clamp_day(
                    i32::from(date.year()),
                    i32::from(date.month()),
                    i32::from(anchor.day()),
                ) == Some(date)
            }
            RepeatRule::Every {
                unit: RepeatUnit::Months,
                n,
            } => {
                let months = (i32::from(date.year()) - i32::from(anchor.year())) * 12
                    + i32::from(date.month())
                    - i32::from(anchor.month());
                months >= 0
                    && months % i32::from(n) == 0
                    && add_months(anchor, months) == Some(date)
            }
            RepeatRule::Every { unit, n } => match step_days(unit, n) {
                Some(step) => (date - anchor).get_days() % step == 0,
                None => false,
            },
        }
    }

    /// The first occurrence on or after `from`, `None` when the recurrence has
    /// ended or cannot be reached (the defensive bound; the arithmetic always
    /// lands well inside it). The anchor is the item's due date; `from` before the
    /// anchor starts at the anchor.
    #[must_use]
    pub fn next_on_or_after(&self, anchor: Date, from: Date) -> Option<Date> {
        let from = from.max(anchor);
        match self.rule {
            RepeatRule::Yearly => self.yearly(anchor, from),
            RepeatRule::Monthly => self.monthly(anchor, from),
            RepeatRule::Every { unit, n } => match unit {
                RepeatUnit::Months => self.every_months(anchor, from, n),
                _ => self.every_days(anchor, from, unit, n),
            },
        }
    }

    /// The yearly walk: the anchor's month and day, clamped, in each year from
    /// `from` on.
    fn yearly(&self, anchor: Date, from: Date) -> Option<Date> {
        let mut year = i32::from(from.year());
        let limit = year.checked_add(MAX_YEARS_AHEAD)?;
        while year <= limit {
            if let Some(candidate) =
                clamp_day(year, i32::from(anchor.month()), i32::from(anchor.day()))
                && candidate >= from
            {
                return self.unended(candidate);
            }
            year += 1;
        }
        None
    }

    /// The monthly walk: the anchor's day, clamped, in each month from `from` on.
    fn monthly(&self, anchor: Date, from: Date) -> Option<Date> {
        let mut year = i32::from(from.year());
        let mut month = i32::from(from.month());
        let limit = year.checked_add(MAX_YEARS_AHEAD)?;
        loop {
            if let Some(candidate) = clamp_day(year, month, i32::from(anchor.day()))
                && candidate >= from
            {
                return self.unended(candidate);
            }
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
            if year > limit {
                return None;
            }
        }
    }

    /// The every-N-months walk: the anchor plus a multiple of `n` months, the
    /// first multiple whose (clamped) date is at or after `from`.
    fn every_months(&self, anchor: Date, from: Date, n: u16) -> Option<Date> {
        let n = i32::from(n);
        if n == 0 {
            return None; // an unvalidated rule computes to nothing
        }
        // `from` is at or after the anchor here, so the difference is non-negative.
        let base = (i32::from(from.year()) - i32::from(anchor.year())) * 12
            + i32::from(from.month())
            - i32::from(anchor.month());
        // The first multiple of `n` at or after `base`.
        let mut k = (base + n - 1) / n * n;
        for _ in 0..MONTHS_WALK_LIMIT {
            if let Some(candidate) = add_months(anchor, k)
                && candidate >= from
            {
                return self.unended(candidate);
            }
            k += n;
        }
        None
    }

    /// The every-N-days-or-weeks walk: the anchor plus `k` steps of `n` (×7) days.
    fn every_days(&self, anchor: Date, from: Date, unit: RepeatUnit, n: u16) -> Option<Date> {
        let step = i64::from(step_days(unit, n)?);
        // `from` is at or after the anchor here, so the difference is non-negative.
        let mut k = (i64::from((from - anchor).get_days()) + step - 1) / step;
        let mut walked = 0;
        while walked < DAYS_WALK_LIMIT {
            // `try_days` keeps the walk panic-free for any step count:
            // a span that cannot be built means the walk cannot land there either.
            let Ok(span) = Span::new().try_days(k * step) else {
                return None;
            };
            if let Some(candidate) = anchor.checked_add(span).ok()
                && candidate >= from
            {
                return self.unended(candidate);
            }
            k += 1;
            walked += 1;
        }
        None
    }

    /// The candidate when the end has not passed it yet.
    fn unended(&self, candidate: Date) -> Option<Date> {
        match self.end {
            Some(end) if candidate > end => None,
            _ => Some(candidate),
        }
    }
}

/// The item-side rule shared by [`crate::item::Item::validate`] and a new item in
/// a change set: a repeating item keeps its anchor date, and the rule itself holds.
///
/// # Errors
///
/// [`DomainError::Invalid`] when `repeat` is set without a `due` date, or the rule
/// or lead time is out of bounds.
pub fn validate_repeat(repeat: Option<&Repeat>, due: Option<Date>) -> Result<(), DomainError> {
    let Some(repeat) = repeat else {
        return Ok(());
    };
    if due.is_none() {
        return Err(DomainError::invalid(
            "repeat",
            "a repeating item needs its anchor date (due)",
        ));
    }
    repeat.validate()
}

impl RepeatRule {
    /// A short phrase for prompts and item lines: "yearly", "monthly",
    /// "every 3 months".
    #[must_use]
    pub fn phrase(&self) -> String {
        match self {
            Self::Yearly => "yearly".to_string(),
            Self::Monthly => "monthly".to_string(),
            Self::Every { unit, n } => {
                let noun = match unit {
                    RepeatUnit::Days => "day",
                    RepeatUnit::Weeks => "week",
                    RepeatUnit::Months => "month",
                };
                format!("every {n} {noun}{}", if *n == 1 { "" } else { "s" })
            }
        }
    }
}

/// The step of an every-N-days-or-weeks rule in days, `None` on overflow or a
/// count of 0 (an unvalidated rule computes to nothing rather than dividing by 0).
fn step_days(unit: RepeatUnit, n: u16) -> Option<i32> {
    let n = i32::from(n);
    if n == 0 {
        return None;
    }
    match unit {
        RepeatUnit::Days => Some(n),
        RepeatUnit::Weeks => n.checked_mul(7),
        RepeatUnit::Months => None,
    }
}

/// The given day clamped to the month's last day, as a date.
fn clamp_day(year: i32, month: i32, day: i32) -> Option<Date> {
    let last = days_in_month(year, month)?;
    Date::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day.min(last)).ok()?,
    )
    .ok()
}

/// The days in a month; `None` for a month number outside 1–12.
fn days_in_month(year: i32, month: i32) -> Option<i32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap(year) { 29 } else { 28 }),
        _ => None,
    }
}

/// Whether the year is a leap year (the Gregorian rule).
fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// The anchor's date `months` later, its day clamped to the month's last day.
fn add_months(anchor: Date, months: i32) -> Option<Date> {
    let total = i64::from(anchor.year()) * 12 + i64::from(anchor.month()) - 1 + i64::from(months);
    let year = i32::try_from(total.div_euclid(12)).ok()?;
    let month = i32::try_from(total.rem_euclid(12) + 1).ok()?;
    clamp_day(year, month, i32::from(anchor.day()))
}

/// The defensive bound of the yearly and monthly walks, in years: no occurrence
/// worth listing is more than this far ahead.
const MAX_YEARS_AHEAD: i32 = 400;
/// The defensive bound of the every-N-months walk, in months.
const MONTHS_WALK_LIMIT: u32 = 4800;
/// The defensive bound of the every-N-days walk, in steps.
const DAYS_WALK_LIMIT: u32 = 4800;

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses a civil date; panics on bad input (tests only).
    fn date(s: &str) -> Date {
        s.parse().unwrap()
    }

    /// A repeat with the given rule and no end or lead.
    fn repeat(rule: RepeatRule) -> Repeat {
        Repeat {
            rule,
            end: None,
            lead_days: None,
        }
    }

    /// Feb 29 lands on Feb 28 in non-leap years, on Feb 29 in leap ones.
    #[test]
    fn feb_29_clamps_in_non_leap_years() {
        let anchor = date("2024-02-29");
        let rep = repeat(RepeatRule::Yearly);
        assert_eq!(
            rep.next_on_or_after(anchor, date("2025-01-01")),
            Some(date("2025-02-28"))
        );
        assert_eq!(
            rep.next_on_or_after(anchor, date("2025-03-01")),
            Some(date("2026-02-28")),
            "Feb 2025 is already past from March"
        );
        assert_eq!(
            rep.next_on_or_after(anchor, date("2027-03-01")),
            Some(date("2028-02-29")),
            "the leap year keeps Feb 29"
        );
        assert!(rep.occurs_on(anchor, date("2027-02-28")));
        assert!(!rep.occurs_on(anchor, date("2027-02-27")));
        assert!(rep.occurs_on(anchor, date("2028-02-29")));
    }

    /// Month-end clamping: a day the month has not gets the month's last day.
    #[test]
    fn month_ends_clamp() {
        let anchor = date("2026-01-31");
        let monthly = repeat(RepeatRule::Monthly);
        assert_eq!(
            monthly.next_on_or_after(anchor, date("2026-02-01")),
            Some(date("2026-02-28"))
        );
        assert_eq!(
            monthly.next_on_or_after(anchor, date("2026-03-01")),
            Some(date("2026-03-31"))
        );
        assert!(monthly.occurs_on(anchor, date("2027-02-28")));
        // Every 3 months from Jan 31: Apr 30, Jul 31, Oct 31.
        let quarterly = repeat(RepeatRule::Every {
            unit: RepeatUnit::Months,
            n: 3,
        });
        assert_eq!(
            quarterly.next_on_or_after(anchor, date("2026-02-15")),
            Some(date("2026-04-30"))
        );
        assert_eq!(
            quarterly.next_on_or_after(anchor, date("2026-05-01")),
            Some(date("2026-07-31"))
        );
        // A yearly Jan 31 stays in January.
        let yearly = repeat(RepeatRule::Yearly);
        assert_eq!(
            yearly.next_on_or_after(anchor, date("2027-06-01")),
            Some(date("2028-01-31"))
        );
    }

    /// Every N days and weeks step from the anchor.
    #[test]
    fn every_n_days_and_weeks() {
        let anchor = date("2026-12-01");
        let ten = repeat(RepeatRule::Every {
            unit: RepeatUnit::Days,
            n: 10,
        });
        assert_eq!(
            ten.next_on_or_after(anchor, date("2026-12-05")),
            Some(date("2026-12-11"))
        );
        assert_eq!(
            ten.next_on_or_after(anchor, date("2026-12-11")),
            Some(date("2026-12-11")),
            "on the occurrence itself"
        );
        assert!(ten.occurs_on(anchor, date("2026-12-21")));
        assert!(!ten.occurs_on(anchor, date("2026-12-20")));
        let two_weeks = repeat(RepeatRule::Every {
            unit: RepeatUnit::Weeks,
            n: 2,
        });
        assert_eq!(
            two_weeks.next_on_or_after(anchor, date("2026-12-16")),
            Some(date("2026-12-29"))
        );
        // A from before the anchor starts at the anchor.
        assert_eq!(
            ten.next_on_or_after(anchor, date("2020-01-01")),
            Some(anchor)
        );
    }

    /// Property-style: for anchors spread over several
    /// years and every `from` in a two-year window, the walk returns the first
    /// occurrence — at or after `from`, an occurrence of the rule, and nothing
    /// in between occurs (the walk skips no day that comes back).
    #[test]
    fn the_walk_lands_on_the_first_occurrence() {
        // Anchors over 4–8 years, including leap days and month-end days.
        let anchors = [
            date("2024-01-31"),
            date("2024-02-29"),
            date("2025-03-15"),
            date("2026-12-31"),
            date("2028-02-29"),
            date("2030-06-01"),
            date("2031-11-30"),
        ];
        let rules = [
            RepeatRule::Yearly,
            RepeatRule::Monthly,
            RepeatRule::Every {
                unit: RepeatUnit::Days,
                n: 1,
            },
            RepeatRule::Every {
                unit: RepeatUnit::Days,
                n: 10,
            },
            RepeatRule::Every {
                unit: RepeatUnit::Weeks,
                n: 2,
            },
            RepeatRule::Every {
                unit: RepeatUnit::Months,
                n: 3,
            },
        ];
        for anchor in anchors {
            for rule in &rules {
                let rep = repeat(*rule);
                let Some(window_end) = anchor.checked_add(Span::new().years(2)).ok() else {
                    continue;
                };
                // Every `from` in the two-year window, day by day.
                let mut from = anchor;
                while from <= window_end {
                    let Some(next) = rep.next_on_or_after(anchor, from) else {
                        panic!("the walk cannot land: {rule:?} from {from}");
                    };
                    assert!(
                        next >= from,
                        "{rule:?}: {next} is before {from} from the anchor {anchor}"
                    );
                    assert!(
                        rep.occurs_on(anchor, next),
                        "{rule:?}: {next} is not an occurrence of the anchor {anchor}"
                    );
                    // Nothing in [from, next) occurs — no occurrence was skipped.
                    let mut day = from;
                    while day < next {
                        assert!(
                            !rep.occurs_on(anchor, day),
                            "{rule:?}: {day} occurs between {from} and {next}"
                        );
                        day = day.checked_add(Span::new().days(1)).unwrap();
                    }
                    from = from.checked_add(Span::new().days(1)).unwrap();
                }
            }
        }
    }

    /// The end is the last occurrence: the day itself still counts, the day after
    /// does not, and nothing comes back after it.
    #[test]
    fn the_end_is_the_last_occurrence() {
        let anchor = date("2026-03-12");
        let mut rep = repeat(RepeatRule::Yearly);
        rep.end = Some(date("2027-03-12"));
        assert_eq!(
            rep.next_on_or_after(anchor, date("2027-03-12")),
            Some(date("2027-03-12"))
        );
        assert_eq!(rep.next_on_or_after(anchor, date("2027-03-13")), None);
        assert!(!rep.occurs_on(anchor, date("2027-03-13")));
        // An end before every occurrence: nothing ever comes back.
        let past = Repeat {
            end: Some(date("2025-01-01")),
            ..repeat(RepeatRule::Yearly)
        };
        assert_eq!(past.next_on_or_after(anchor, date("2026-01-01")), None);
    }

    /// Civil-date arithmetic never touches a time zone: occurrences across a DST
    /// changeover (Bulgaria, 2026-03-29) land exactly.
    #[test]
    fn occurrences_are_dst_free() {
        let anchor = date("2026-03-28");
        let rep = repeat(RepeatRule::Yearly);
        assert_eq!(
            rep.next_on_or_after(anchor, date("2026-03-29")),
            Some(date("2027-03-28")),
            "the day after the changeover, exactly a year on"
        );
        let daily = repeat(RepeatRule::Every {
            unit: RepeatUnit::Days,
            n: 1,
        });
        assert_eq!(
            daily.next_on_or_after(anchor, date("2026-03-28")),
            Some(date("2026-03-28"))
        );
        assert_eq!(
            daily.next_on_or_after(anchor, date("2026-03-29")),
            Some(date("2026-03-29")),
            "no skipped or doubled day across the changeover"
        );
        assert_eq!(
            daily.next_on_or_after(anchor, date("2026-03-30")),
            Some(date("2026-03-30"))
        );
    }

    /// The validation rules: every-N counts by at least 1, the lead is within the
    /// cap, a lead of 0 (only the due-day line) is fine.
    #[test]
    fn the_rules_are_validated() {
        assert!(repeat(RepeatRule::Yearly).validate().is_ok());
        let zero = RepeatRule::Every {
            unit: RepeatUnit::Days,
            n: 0,
        };
        assert!(repeat(zero).validate().is_err(), "every 0 days is refused");
        let long = Repeat {
            lead_days: Some(MAX_LEAD_DAYS + 1),
            ..repeat(RepeatRule::Yearly)
        };
        assert!(long.validate().is_err(), "an over-long lead is refused");
        let zero_lead = Repeat {
            lead_days: Some(0),
            ..repeat(RepeatRule::Yearly)
        };
        assert!(zero_lead.validate().is_ok());
        assert_eq!(zero_lead.lead_days(), 0);
        assert_eq!(repeat(RepeatRule::Yearly).lead_days(), DEFAULT_LEAD_DAYS);
        // The item-side rule: a repeating item needs its anchor.
        assert!(validate_repeat(None, None).is_ok());
        assert!(validate_repeat(Some(&repeat(RepeatRule::Yearly)), None).is_err());
        assert!(validate_repeat(Some(&repeat(RepeatRule::Yearly)), Some(anchor_of())).is_ok());
    }

    /// An anchor date for the validation tests.
    fn anchor_of() -> Date {
        date("2026-03-12")
    }

    /// The phrases prompts and lines show.
    #[test]
    fn the_phrases_read_plainly() {
        assert_eq!(RepeatRule::Yearly.phrase(), "yearly");
        assert_eq!(RepeatRule::Monthly.phrase(), "monthly");
        assert_eq!(
            repeat(RepeatRule::Every {
                unit: RepeatUnit::Months,
                n: 3
            })
            .rule
            .phrase(),
            "every 3 months"
        );
        assert_eq!(
            repeat(RepeatRule::Every {
                unit: RepeatUnit::Days,
                n: 1
            })
            .rule
            .phrase(),
            "every 1 day"
        );
        assert_eq!(
            repeat(RepeatRule::Every {
                unit: RepeatUnit::Weeks,
                n: 2
            })
            .rule
            .phrase(),
            "every 2 weeks"
        );
    }
}
