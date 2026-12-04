//! Date values: their text form, and the span of unix seconds each covers in the reader's zone.

use time::{Date, Month};

use super::ast::{DateExpr, DateUnit};

/// The longest relative span accepted, in its unit: a thousand years, far past any library and
/// short of the dates a span can reach back to from any today.
fn max_units(unit: DateUnit) -> u32 {
    match unit {
        DateUnit::Days => 365_000,
        DateUnit::Weeks => 52_000,
        DateUnit::Months => 12_000,
        DateUnit::Years => 1_000,
    }
}

pub(crate) fn parse_date(s: &str) -> Option<DateExpr> {
    match s {
        "today" => return Some(DateExpr::Today),
        "yesterday" => return Some(DateExpr::Yesterday),
        _ => {}
    }
    if let Some(unit) = s.chars().last().and_then(unit_of) {
        let digits = &s[..s.len() - 1];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let n: u32 = digits.parse().ok()?;
            return (1..=max_units(unit))
                .contains(&n)
                .then_some(DateExpr::Last(n, unit));
        }
        return None;
    }
    let parts: Vec<&str> = s.split('-').collect();
    let num = |p: &str, len: usize| {
        (p.len() == len && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<i32>().ok())
            .flatten()
    };
    match parts.as_slice() {
        [y] => Some(DateExpr::Year(num(y, 4)?)),
        [y, m] => {
            let (y, m) = (num(y, 4)?, num(m, 2)?);
            (1..=12).contains(&m).then_some(DateExpr::Month(y, m as u8))
        }
        [y, m, d] => {
            let (y, m, d) = (num(y, 4)?, num(m, 2)?, num(d, 2)?);
            let month = Month::try_from(u8::try_from(m).ok()?).ok()?;
            Date::from_calendar_date(y, month, u8::try_from(d).ok()?).ok()?;
            Some(DateExpr::Day(y, m as u8, d as u8))
        }
        _ => None,
    }
}

fn unit_of(c: char) -> Option<DateUnit> {
    Some(match c {
        'd' => DateUnit::Days,
        'w' => DateUnit::Weeks,
        'm' => DateUnit::Months,
        'y' => DateUnit::Years,
        _ => return None,
    })
}

pub(crate) fn print_date(d: &DateExpr) -> String {
    match d {
        DateExpr::Year(y) => format!("{y:04}"),
        DateExpr::Month(y, m) => format!("{y:04}-{m:02}"),
        DateExpr::Day(y, m, d) => format!("{y:04}-{m:02}-{d:02}"),
        DateExpr::Today => "today".into(),
        DateExpr::Yesterday => "yesterday".into(),
        DateExpr::Last(n, unit) => format!("{n}{}", unit.letter()),
    }
}

/// The first day of the expression and the first day after it.
fn days(d: &DateExpr, today: Date) -> Option<(Date, Date)> {
    let month = |m: u8| Month::try_from(m).ok();
    Some(match *d {
        DateExpr::Year(y) => (
            Date::from_calendar_date(y, Month::January, 1).ok()?,
            Date::from_calendar_date(y + 1, Month::January, 1).ok()?,
        ),
        DateExpr::Month(y, m) => {
            let start = Date::from_calendar_date(y, month(m)?, 1).ok()?;
            let next = if m == 12 {
                Date::from_calendar_date(y + 1, Month::January, 1).ok()?
            } else {
                Date::from_calendar_date(y, month(m + 1)?, 1).ok()?
            };
            (start, next)
        }
        DateExpr::Day(y, m, d) => {
            let day = Date::from_calendar_date(y, month(m)?, d).ok()?;
            (day, day.next_day()?)
        }
        DateExpr::Today => (today, today.next_day()?),
        DateExpr::Yesterday => (today.previous_day()?, today),
        DateExpr::Last(n, unit) => {
            let end = today.next_day()?;
            let start = match unit {
                DateUnit::Days => end.checked_sub(time::Duration::days(i64::from(n)))?,
                DateUnit::Weeks => end.checked_sub(time::Duration::weeks(i64::from(n)))?,
                DateUnit::Months => months_back(end, n)?,
                DateUnit::Years => months_back(end, n.checked_mul(12)?)?,
            };
            (start, end)
        }
    })
}

/// `day` moved back `n` calendar months, kept within the month it lands in.
fn months_back(day: Date, n: u32) -> Option<Date> {
    let index = i64::from(day.year()) * 12 + i64::from(u8::from(day.month())) - 1 - i64::from(n);
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(index.rem_euclid(12) + 1).ok()?).ok()?;
    let last = time::util::days_in_month(month, year);
    Date::from_calendar_date(year, month, day.day().min(last)).ok()
}

/// `[start, end)` in unix seconds: midnight starting the span to midnight after it, in a zone
/// `offset_s` seconds east of UTC.
pub(crate) fn bounds(d: &DateExpr, today: Date, offset_s: i64) -> Option<(i64, i64)> {
    let (start, end) = days(d, today)?;
    let midnight = |day: Date| {
        time::PrimitiveDateTime::new(day, time::Time::MIDNIGHT)
            .assume_utc()
            .unix_timestamp()
            - offset_s
    };
    Some((midnight(start), midnight(end)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn every_form_parses_and_prints_back() {
        for s in [
            "2024",
            "2024-03",
            "2024-02-29",
            "today",
            "yesterday",
            "7d",
            "2w",
            "3m",
            "1y",
        ] {
            assert_eq!(print_date(&parse_date(s).unwrap()), s);
        }
        for s in [
            "2023-02-29",
            "2024-13",
            "2024-3",
            "24",
            "0d",
            "d",
            "7x",
            "-7d",
            "1999999d",
        ] {
            assert_eq!(parse_date(s), None, "{s}");
        }
    }

    #[test]
    fn relative_spans_end_with_today() {
        let today = date!(2026 - 03 - 31);
        let day = |d: Date| {
            time::PrimitiveDateTime::new(d, time::Time::MIDNIGHT)
                .assume_utc()
                .unix_timestamp()
        };
        assert_eq!(
            bounds(&DateExpr::Last(7, DateUnit::Days), today, 0),
            Some((day(date!(2026 - 03 - 25)), day(date!(2026 - 04 - 01))))
        );
        assert_eq!(
            bounds(&DateExpr::Last(1, DateUnit::Months), today, 0),
            Some((day(date!(2026 - 03 - 01)), day(date!(2026 - 04 - 01))))
        );
        assert_eq!(
            bounds(
                &DateExpr::Last(1, DateUnit::Years),
                date!(2024 - 02 - 28),
                0
            ),
            Some((day(date!(2023 - 02 - 28)), day(date!(2024 - 02 - 29))))
        );
        assert_eq!(
            bounds(&DateExpr::Yesterday, today, 3600),
            Some((day(date!(2026 - 03 - 30)) - 3600, day(today) - 3600)),
            "an hour east of UTC, a day starts an hour earlier in UTC"
        );
        assert_eq!(
            bounds(&DateExpr::Month(2024, 12), today, 0),
            Some((day(date!(2024 - 12 - 01)), day(date!(2025 - 01 - 01))))
        );
    }
}
