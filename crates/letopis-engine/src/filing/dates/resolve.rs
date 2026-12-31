//! Landing a due shape on a date: the calendar math against the capture's said time in
//! the user's zone.

use super::{Due, Period};
use jiff::Span;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// Resolves the shape to a date: the calendar math against the capture's said time
/// in the user's zone. Every shape lands on a date; `None` only when
/// the arithmetic overflows — bounded shapes cannot, and the caller drops such a
/// date with a warning, never guessing.
#[must_use]
pub fn resolve(due: &Due, said_at: Timestamp, tz: &TimeZone) -> Option<Date> {
    let today = said_at.to_zoned_datetime(tz.clone()).date();
    match due {
        Due::Date(date) => Some(*date),
        Due::In { unit, n } => said_at
            .to_zoned_datetime(tz.clone())
            .checked_add(unit.span(*n))
            .ok()
            .map(|zoned| zoned.date()),
        Due::EndOf { period, offset } => end_of(today, *period, *offset),
        Due::Weekday { day, offset } => {
            let at = i64::from(*day) - 1; // jiff's monday-zero offset
            let now = i64::from(today.weekday().to_monday_zero_offset());
            let mut days = (at - now).rem_euclid(7);
            // Never today: the same weekday means the one a week later.
            if days == 0 {
                days = 7;
            }
            shift(today, days + 7 * *offset)
        }
        Due::Month { month, day, year } => month_date(today, *month, *day, *year),
    }
}

/// The end of the period `offset` periods from today's: the week's
/// Sunday, the month's last day, December 31.
fn end_of(today: Date, period: Period, offset: i64) -> Option<Date> {
    match period {
        Period::Week => {
            // The week ends on its Sunday: 6 − today's monday-zero offset days away,
            // then whole weeks forward (offset 0 is this week's Sunday).
            let now = i64::from(today.weekday().to_monday_zero_offset());
            shift(today, 6 - now + 7 * offset)
        }
        Period::Month => {
            let first = Date::new(today.year(), today.month(), 1)
                .ok()?
                .checked_add(Span::new().months(offset))
                .ok()?;
            last_day(first)
        }
        Period::Year => Date::new(today.year(), 12, 31)
            .ok()?
            .checked_add(Span::new().years(offset))
            .ok(),
    }
}

/// The next occurrence of `month` on or after `today`: `day` when the month has that
/// day (a day it does not have falls to its last day), else the month's last day. A
/// month already past means next year's occurrence. When `year` is given explicitly,
/// that year is used as-is (never replaced by next-occurrence math).
fn month_date(today: Date, month: u8, day: Option<u8>, year: Option<i16>) -> Option<Date> {
    let month = i8::try_from(month).ok()?;
    if let Some(year) = year {
        let end = last_day(Date::new(year, month, 1).ok()?)?;
        let last = i64::from(end.day());
        let day = match day {
            Some(day) => i64::from(day).min(last),
            None => last,
        };
        return Date::new(year, month, i8::try_from(day).ok()?).ok();
    }
    let next = today.year().checked_add(1)?;
    for year in [today.year(), next] {
        let end = last_day(Date::new(year, month, 1).ok()?)?;
        let last = i64::from(end.day());
        let day = match day {
            Some(day) => i64::from(day).min(last),
            None => last,
        };
        let date = Date::new(year, month, i8::try_from(day).ok()?).ok()?;
        if date >= today {
            return Some(date);
        }
    }
    // The next year's occurrence is always on or after today's day, so this never runs.
    None
}

/// The last day of the month containing `first` (its first day): the first of the
/// next month, minus a day.
fn last_day(first: Date) -> Option<Date> {
    first
        .checked_add(Span::new().months(1))
        .ok()?
        .checked_sub(Span::new().days(1))
        .ok()
}

/// The date `days` away from `day` (negative goes back).
fn shift(day: Date, days: i64) -> Option<Date> {
    day.checked_add(Span::new().days(days)).ok()
}
