//! Reading one due value: an exact `YYYY-MM-DD` date or one of the structured shapes;
//! anything else is refused here (R13), never guessed.

use super::{Due, MAX_WEEKS, OffsetUnit, Period};
use jiff::civil::Date;
use serde_json::{Map, Value};

/// Reads one due value: an exact `YYYY-MM-DD` date, or one of the shapes. Anything
/// else is an error — the repair path names it (R13), nothing is guessed.
pub(super) fn parse(value: &Value) -> Result<Due, String> {
    if let Value::String(text) = value {
        return text
            .parse::<Date>()
            .map(Due::Date)
            .map_err(|_| format!("\"{text}\" is not a YYYY-MM-DD date or a due shape"));
    }
    let Value::Object(map) = value else {
        return Err("a due is a YYYY-MM-DD string or a shape object".to_string());
    };
    if map.is_empty() {
        return Err("an empty due object is not a shape".to_string());
    }
    let shape = map
        .keys()
        .find(|key| matches!(key.as_str(), "in" | "end_of" | "weekday" | "month"));
    let Some(shape) = shape else {
        return Err(format!(
            "the due keys {:?} are not a shape (in, end_of, weekday, month)",
            map.keys().collect::<Vec<_>>()
        ));
    };
    match shape.as_str() {
        "in" => parse_in(map),
        "end_of" => parse_end_of(map),
        "weekday" => parse_weekday(map),
        // The find above guarantees this is "month".
        _ => parse_month(map),
    }
}

/// `{"in": {...}}`: exactly one of days/weeks/months/years, bounded by
/// [`MAX_DAYS`](super::MAX_DAYS) days' worth.
fn parse_in(map: &Map<String, Value>) -> Result<Due, String> {
    reject_extra(map, &["in"])?;
    let Some(Value::Object(units)) = map.get("in") else {
        return Err(
            "\"in\" takes an object with one unit: days, weeks, months or years".to_string(),
        );
    };
    let (key, value) = units
        .iter()
        .next()
        .ok_or("\"in\" needs one unit: days, weeks, months or years")?;
    if units.len() > 1 {
        return Err("\"in\" takes exactly one unit, not two".to_string());
    }
    let unit = match key.as_str() {
        "days" => OffsetUnit::Days,
        "weeks" => OffsetUnit::Weeks,
        "months" => OffsetUnit::Months,
        "years" => OffsetUnit::Years,
        other => {
            return Err(format!(
                "\"{other}\" is not an offset unit (days, weeks, months, years)"
            ));
        }
    };
    let n = integer(value, unit.key())?;
    let magnitude = n.checked_abs().ok_or("\"in\" offset is out of range")?;
    if magnitude > unit.max() {
        return Err(format!(
            "{} {} is out of range (at most {} {})",
            magnitude,
            unit.key(),
            unit.max(),
            unit.key()
        ));
    }
    Ok(Due::In { unit, n })
}

/// `{"end_of": "week"}` (month, year), optional `"offset": n`.
fn parse_end_of(map: &Map<String, Value>) -> Result<Due, String> {
    reject_extra(map, &["end_of", "offset"])?;
    let period = match map.get("end_of").and_then(Value::as_str) {
        Some("week") => Period::Week,
        Some("month") => Period::Month,
        Some("year") => Period::Year,
        Some(other) => {
            return Err(format!(
                "\"{other}\" is not an end_of period (week, month, year)"
            ));
        }
        None => return Err("\"end_of\" takes \"week\", \"month\" or \"year\"".to_string()),
    };
    let offset = optional_offset(map, period.max())?;
    Ok(Due::EndOf { period, offset })
}

/// `{"weekday": 1..=7}` (ISO, Monday = 1), optional `"offset": n` (weeks).
fn parse_weekday(map: &Map<String, Value>) -> Result<Due, String> {
    reject_extra(map, &["weekday", "offset"])?;
    let day = map
        .get("weekday")
        .and_then(Value::as_i64)
        .ok_or("\"weekday\" must be a whole number 1 to 7 (ISO, Monday = 1)")?;
    if !(1..=7).contains(&day) {
        return Err(format!(
            "weekday {day} is out of range (1 to 7, Monday = 1)"
        ));
    }
    let offset = optional_offset(map, MAX_WEEKS)?;
    Ok(Due::Weekday {
        // 1..=7 is lossless into u8.
        day: day as u8,
        offset,
    })
}

/// `{"month": 1..=12}`, optional `"day": 1..=31`, optional `"year": YYYY`.
fn parse_month(map: &Map<String, Value>) -> Result<Due, String> {
    reject_extra(map, &["month", "day", "year"])?;
    let month = map
        .get("month")
        .and_then(Value::as_i64)
        .ok_or("\"month\" must be a whole number 1 to 12")?;
    if !(1..=12).contains(&month) {
        return Err(format!("month {month} is out of range (1 to 12)"));
    }
    let day = match map.get("day") {
        None => None,
        Some(value) => {
            let day = integer(value, "day")?;
            if !(1..=31).contains(&day) {
                return Err(format!("day {day} is out of range (1 to 31)"));
            }
            // 1..=31 is lossless into u8.
            Some(day as u8)
        }
    };
    let year = match map.get("year") {
        None => None,
        Some(value) => {
            let year = integer(value, "year")?;
            let year = i16::try_from(year).map_err(|_| format!("year {year} is out of range"))?;
            // jiff civil dates are 1..=9999, but keep a sane lower bound too.
            if !(1..=9999).contains(&i32::from(year)) {
                return Err(format!("year {year} is out of range (1 to 9999)"));
            }
            Some(year)
        }
    };
    Ok(Due::Month {
        // 1..=12 is lossless into u8.
        month: month as u8,
        day,
        year,
    })
}

/// The whole number `value` must be, named for the error.
fn integer(value: &Value, what: &str) -> Result<i64, String> {
    value
        .as_i64()
        .ok_or_else(|| format!("\"{what}\" must be a whole number"))
}

/// The optional `"offset": n`, bounded by `max`: whole periods forward, 0 for this
/// one, never back — only `in` takes a negative number (a past event). 0 when absent.
fn optional_offset(map: &Map<String, Value>, max: i64) -> Result<i64, String> {
    let Some(value) = map.get("offset") else {
        return Ok(0);
    };
    let n = integer(value, "offset")?;
    if !(0..=max).contains(&n) {
        return Err(format!("offset {n} must be 0 or more (at most {max})"));
    }
    Ok(n)
}

/// Refuses keys the shape does not take (R13: an unknown key is a repair, never a
/// guess).
fn reject_extra(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    let extra: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|key| !allowed.contains(key))
        .collect();
    if extra.is_empty() {
        Ok(())
    } else {
        Err(format!("the due shape takes no {} key", extra.join(", ")))
    }
}
