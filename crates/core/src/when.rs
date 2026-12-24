use anyhow::{Context, Result, bail};
use jiff::{ToSpan, Unit, ZonedDateTime, civil};

/// Read a time such as `3h`, `2d`, `14:00`, `tomorrow`, `monday 9:30` or `2026-12-24 14:00`.
/// A day without a time means 09:00.
pub fn parse(input: &str, now: &ZonedDateTime) -> Result<i64> {
    let text = input.trim().to_lowercase();
    let help = || format!("cannot read \"{input}\"; try 3h, 14:00, tomorrow, or 2026-12-24 14:00");
    if let Some(unit) = text.chars().last().filter(|c| "mhd".contains(*c))
        && let Ok(n) = text[..text.len() - 1].trim().parse::<i32>()
    {
        if !(1..=100_000).contains(&n) {
            bail!(help());
        }
        let span = match unit {
            'm' => n.minutes(),
            'h' => n.hours(),
            _ => n.days(),
        };
        return Ok(now.checked_add(span)?.timestamp().as_second());
    }
    let (day, time) = match text.split_once(' ') {
        Some((d, t)) => (Some(d), Some(t.trim().trim_start_matches("at ").trim())),
        None if text.contains(':') => (None, Some(text.as_str())),
        None => (Some(text.as_str()), None),
    };
    let time = match time {
        Some(t) => clock(t).with_context(help)?,
        None => civil::time(9, 0, 0, 0),
    };
    let today = now.date();
    let date = match day {
        None => today,
        Some("today") => today,
        Some("tomorrow") => today.tomorrow()?,
        Some(d) => match weekday(d) {
            Some(w) => today.nth_weekday(1, w)?,
            None => d.parse::<civil::Date>().ok().with_context(help)?,
        },
    };
    let mut at = date.to_datetime(time).to_zoned_datetime(now.time_zone().clone())?;
    if day.is_none() && at <= *now {
        at = at.checked_add(1.day())?;
    }
    if at <= *now {
        bail!("\"{input}\" is in the past");
    }
    Ok(at.timestamp().as_second())
}

fn clock(t: &str) -> Option<civil::Time> {
    let (h, m) = t.split_once(':').unwrap_or((t, "0"));
    civil::Time::new(h.parse().ok()?, m.parse().ok()?, 0, 0).ok()
}

fn weekday(d: &str) -> Option<civil::Weekday> {
    use civil::Weekday::*;
    Some(match d {
        "monday" | "mon" => Monday,
        "tuesday" | "tue" => Tuesday,
        "wednesday" | "wed" => Wednesday,
        "thursday" | "thu" => Thursday,
        "friday" | "fri" => Friday,
        "saturday" | "sat" => Saturday,
        "sunday" | "sun" => Sunday,
        _ => return None,
    })
}

/// Snoozed until something changes on the task.
pub const UNTIL_CHANGE: i64 = i64::MAX;
const DAY_ENDS: i8 = 17;

/// The choices of the snooze menu, as a label and a time.
pub fn snooze_choices(now: &ZonedDateTime) -> Vec<(&'static str, i64)> {
    let mut out = vec![("3 hours", now.timestamp().as_second() + 3 * 3600)];
    // Pointless once the working day is nearly over.
    if now.hour() < DAY_ENDS - 1
        && let Ok(end) = parse(&format!("{DAY_ENDS}:00"), now)
    {
        out.push(("End of day", end));
    }
    if let Ok(t) = parse("tomorrow", now) {
        out.push(("Tomorrow", t));
    }
    out.push(("Until something changes", UNTIL_CHANGE));
    out
}

pub fn snooze_choices_now() -> Vec<(&'static str, i64)> {
    snooze_choices(&ZonedDateTime::now())
}

/// Short age, such as `12 min` or `3 d`.
pub fn ago(at: i64, now: i64) -> String {
    let s = (now - at).max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86400 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86400),
    }
}

/// Local date and time for a due or snooze time.
pub fn show(at: i64) -> String {
    if at == UNTIL_CHANGE {
        return "something changes".into();
    }
    let Ok(ts) = jiff::Timestamp::from_second(at) else { return String::new() };
    let z = ts.to_zoned_datetime(jiff::tz::TimeZone::system());
    let today = ZonedDateTime::now().date();
    let days = today.until((Unit::Day, z.date())).map(|s| s.get_days()).unwrap_or(99);
    match days {
        0 => format!("today {}", z.strftime("%H:%M")),
        1 => format!("tomorrow {}", z.strftime("%H:%M")),
        _ => z.strftime("%a %-d %b %H:%M").to_string(),
    }
}

/// The day of a moment, such as `Sun 3 Jan`. Midnight counts as the end of the day before.
pub fn day(at: i64) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(at - 1) else { return String::new() };
    ts.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%a %-d %b").to_string()
}

/// The day as `2026-01-31`.
pub fn date(at: i64) -> String {
    jiff::Timestamp::from_second(at).map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).date().to_string()).unwrap_or_default()
}

/// Whole calendar days between two moments, in the local time zone.
pub fn days_ago(at: i64, now: i64) -> i32 {
    let day = |s| jiff::Timestamp::from_second(s).map(|t| t.to_zoned_datetime(jiff::tz::TimeZone::system()).date());
    let (Ok(at), Ok(now)) = (day(at), day(now)) else { return i32::MAX };
    at.until((Unit::Day, now)).map_or(i32::MAX, |s| s.get_days())
}

/// Read a time relative to the present, in the local time zone.
pub fn parse_local(input: &str) -> Result<i64> {
    parse(input, &ZonedDateTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(input: &str) -> String {
        // A Wednesday.
        let now: ZonedDateTime = "2026-12-23T12:00:00+01:00[Europe/Berlin]".parse().unwrap();
        match parse(input, &now) {
            Ok(s) => jiff::Timestamp::from_second(s)
                .unwrap()
                .to_zoned_datetime(now.time_zone().clone())
                .strftime("%F %H:%M")
                .to_string(),
            Err(_) => "error".into(),
        }
    }

    #[test]
    fn reads_times() {
        assert_eq!(at("3h"), "2026-12-23 15:00");
        assert_eq!(at("2d"), "2026-12-25 12:00");
        assert_eq!(at("14:00"), "2026-12-23 14:00");
        assert_eq!(at("9:30"), "2026-12-24 09:30");
        assert_eq!(at("tomorrow"), "2026-12-24 09:00");
        assert_eq!(at("Tomorrow at 14:00"), "2026-12-24 14:00");
        assert_eq!(at("monday 10"), "2026-12-28 10:00");
        assert_eq!(at("2026-12-24 08:15"), "2026-12-24 08:15");
    }

    #[test]
    fn snooze_menu_fits_the_time_of_day() {
        let labels = |t: &str| -> Vec<&str> {
            let now: ZonedDateTime = format!("2026-12-23T{t}:00+01:00[Europe/Berlin]").parse().unwrap();
            let c = snooze_choices(&now);
            assert!(c.iter().all(|c| c.1 > now.timestamp().as_second()));
            c.into_iter().map(|c| c.0).collect()
        };
        assert_eq!(labels("10:00"), ["3 hours", "End of day", "Tomorrow", "Until something changes"]);
        assert_eq!(labels("16:30"), ["3 hours", "Tomorrow", "Until something changes"]);
    }

    #[test]
    fn rejects_nonsense_and_the_past() {
        for bad in ["", "soon", "today 9:00", "2020-01-01", "25:00", "0h", "é", "tomorrow noon"] {
            assert_eq!(at(bad), "error", "{bad}");
        }
    }
}
