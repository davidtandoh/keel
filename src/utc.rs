use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

pub const DAY_SECONDS: i64 = 86_400;

fn month_days(year: i64, month: usize) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
    .get(month.checked_sub(1)?)
    .copied()
}

fn number(text: &str, start: usize, end: usize) -> Option<i64> {
    let digits = text.get(start..end)?;
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse().ok())?
}

fn first_day_of_year(year: i64) -> i64 {
    let previous = year - 1;
    // 719162 days precede 1970-01-01 in the Gregorian calendar.
    365 * previous + previous / 4 - previous / 100 + previous / 400 - 719_162
}

pub fn date_days(date: &str) -> Option<i64> {
    if date.len() != 10 || date.get(4..5)? != "-" || date.get(7..8)? != "-" {
        return None;
    }
    let year = number(date, 0, 4)?;
    let month = usize::try_from(number(date, 5, 7)?).ok()?;
    let day = number(date, 8, 10)?;
    if year == 0 || !(1..=month_days(year, month)?).contains(&day) {
        return None;
    }
    let preceding_months: i64 = (1..month).filter_map(|month| month_days(year, month)).sum();
    Some(first_day_of_year(year) + preceding_months + day - 1)
}

pub fn now_days() -> Result<i64> {
    let seconds = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    Ok(seconds / DAY_SECONDS)
}

pub fn current_date() -> Result<String> {
    date_from_days(now_days()?)
}

pub fn date_from_days(mut days: i64) -> Result<String> {
    let mut year = 1970;
    while days >= month_days(year, 2).map_or(365, |february| 337 + february) {
        days -= month_days(year, 2).map_or(365, |february| 337 + february);
        year += 1;
    }
    for month in 1..=12 {
        if let Some(length) = month_days(year, month) {
            if days < length {
                return Ok(format!("{year:04}-{month:02}-{:02}", days + 1));
            }
            days -= length;
        }
    }
    anyhow::bail!("could not compute current UTC date")
}

pub fn timestamp(text: &str) -> Option<(i64, u32)> {
    let day = date_days(text.get(..10)?)?;
    if text.len() == 10 {
        return Some((day * DAY_SECONDS, 0));
    }
    if !matches!(text.get(10..11)?, "T" | "t")
        || text.get(13..14)? != ":"
        || text.get(16..17)? != ":"
    {
        return None;
    }
    let hour = number(text, 11, 13)?;
    let minute = number(text, 14, 16)?;
    let second = number(text, 17, 19)?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut zone = text.get(19..)?;
    let mut nanos = 0;
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        nanos = fraction.get(..digits)?.parse::<u32>().ok()? * 10_u32.pow(9 - digits as u32);
        zone = fraction.get(digits..)?;
    }
    let mut seconds = day * DAY_SECONDS + hour * 3600 + minute * 60 + second;
    if !matches!(zone, "Z" | "z") {
        let sign = match zone.get(..1)? {
            "+" => 1,
            "-" => -1,
            _ => return None,
        };
        if zone.len() != 6 || zone.get(3..4)? != ":" {
            return None;
        }
        let hours = number(zone, 1, 3)?;
        let minutes = number(zone, 4, 6)?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        seconds -= sign * (hours * 3600 + minutes * 60);
    }
    Some((seconds, nanos))
}

/// Normalize a validated timestamp to UTC for display.
pub fn format_timestamp((seconds, nanos): (i64, u32)) -> Option<String> {
    let days = seconds.div_euclid(DAY_SECONDS);
    if days < first_day_of_year(1) || days >= first_day_of_year(10_000) {
        return None;
    }
    let (mut low, mut high) = (1, 10_000);
    while low + 1 < high {
        let mid = (low + high) / 2;
        if first_day_of_year(mid) <= days {
            low = mid;
        } else {
            high = mid;
        }
    }
    let mut day = days - first_day_of_year(low);
    for month in 1..=12 {
        let length = month_days(low, month)?;
        if day < length {
            let date = format!("{low:04}-{month:02}-{:02}", day + 1);
            let within_day = seconds.rem_euclid(DAY_SECONDS);
            let clock = format!(
                "{:02}:{:02}:{:02}",
                within_day / 3600,
                within_day / 60 % 60,
                within_day % 60
            );
            return Some(if nanos == 0 {
                format!("{date}T{clock}Z")
            } else {
                let fraction = format!("{nanos:09}");
                format!("{date}T{clock}.{}Z", fraction.trim_end_matches('0'))
            });
        }
        day -= length;
    }
    None
}

pub fn days_at(text: &str) -> Result<i64> {
    let (seconds, _) = timestamp(text).context("invalid UTC date or timestamp")?;
    Ok(seconds.div_euclid(DAY_SECONDS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_dates_and_orders_timestamps_by_actual_time() {
        assert_eq!(date_days("1970-01-01"), Some(0));
        assert_eq!(date_days("2000-02-29"), Some(11016));
        assert_eq!(date_days("1900-02-29"), None);
        assert_eq!(date_days("2000-13-01"), None);
        assert_eq!(
            timestamp("1970-01-01T02:30:00.5+02:30"),
            Some((0, 500_000_000))
        );
        assert_eq!(
            timestamp("2000-03-01T00:30:00.5+01:00").and_then(format_timestamp),
            Some("2000-02-29T23:30:00.5Z".into())
        );
        assert_eq!(
            format_timestamp((-1, 0)),
            Some("1969-12-31T23:59:59Z".into())
        );
        assert_eq!(timestamp("1970-01-01T00:00:00"), None);
        assert_eq!(timestamp("1970-01-01T00:00:00.Z"), None);
    }
}
