use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};

use crate::context::is_date;

// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

fn date_days(date: &str) -> Option<i64> {
    if !is_date(date) {
        return None;
    }
    let part = |r: std::ops::Range<usize>| date[r].parse::<i64>().ok();
    Some(days_from_civil(part(0..4)?, part(5..7)?, part(8..10)?))
}

pub fn add_days(date: &str, n: i64) -> Option<String> {
    let (y, m, d) = civil_from_days(date_days(date)? + n);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

// Whole days from `a` to `b` (both YYYY-MM-DD).
pub fn days_between(a: &str, b: &str) -> Option<i64> {
    Some(date_days(b)? - date_days(a)?)
}

fn system_epoch(t: &SYSTEMTIME) -> i64 {
    days_from_civil(t.wYear.into(), t.wMonth.into(), t.wDay.into()) * 86_400
        + i64::from(t.wHour) * 3600
        + i64::from(t.wMinute) * 60
        + i64::from(t.wSecond)
}

pub fn epoch_now() -> i64 {
    system_epoch(&unsafe { GetSystemTime() })
}

// "YYYY-MM-DDTHH:MM:SS" for an epoch, in whatever zone the epoch was shifted to.
pub fn iso(epoch: i64) -> String {
    let (y, m, d) = civil_from_days(epoch.div_euclid(86_400));
    let secs = epoch.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

// Parses "YYYY-MM-DD[THH:MM[:SS[.ffffff]]][Z|±HH:MM]" to a UTC epoch; no offset means `default_offset`.
pub fn parse_iso(s: &str, default_offset: i64) -> Option<i64> {
    let days = date_days(s.get(..10)?)?;
    let rest = s.get(10..).unwrap_or("");
    let Some(time) = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' ')) else {
        return Some(days * 86_400 - default_offset);
    };
    let num = |r: std::ops::Range<usize>| time.get(r).and_then(|v| v.parse::<i64>().ok());
    let (h, m) = (num(0..2)?, num(3..5)?);
    let sec = if time.as_bytes().get(5) == Some(&b':') {
        num(6..8)?
    } else {
        0
    };
    let zone = time
        .find(['Z', '+'])
        .or_else(|| time.get(1..)?.find('-').map(|i| i + 1));
    let offset = match zone.map(|i| &time[i..]) {
        Some("Z") => 0,
        Some(z) if z.len() >= 6 => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            sign * (z[1..3].parse::<i64>().ok()? * 3600 + z[4..6].parse::<i64>().ok()? * 60)
        }
        _ => default_offset,
    };
    Some(days * 86_400 + h * 3600 + m * 60 + sec - offset)
}

// The machine's local clock, which Python Vesper also treats as the user's zone.
#[derive(Clone, Copy)]
pub struct Local {
    pub utc: i64,
    pub offset: i64,
}

impl Local {
    pub fn now() -> Local {
        let utc = epoch_now();
        let local = system_epoch(&unsafe { GetLocalTime() });
        // Round to the minute: the two reads can straddle a second boundary.
        let offset = ((local - utc) as f64 / 60.0).round() as i64 * 60;
        Local { utc, offset }
    }

    pub fn local(&self) -> i64 {
        self.utc + self.offset
    }

    pub fn today(&self) -> String {
        iso(self.local())[..10].to_string()
    }

    pub fn minutes_of_day(&self) -> i64 {
        self.local().rem_euclid(86_400) / 60
    }

    // "2026-11-30T17:05:00+08:00", the shape Python's datetime.isoformat() writes.
    pub fn stamp(&self, utc: i64) -> String {
        let sign = if self.offset < 0 { '-' } else { '+' };
        let off = self.offset.abs();
        format!(
            "{}{sign}{:02}:{:02}",
            iso(utc + self.offset),
            off / 3600,
            off / 60 % 60
        )
    }
}

// "HH:MM" -> minutes past midnight.
pub fn hm(text: &str, default: i64) -> i64 {
    text.split_once(':')
        .and_then(|(h, m)| Some(h.trim().parse::<i64>().ok()? * 60 + m.trim().parse::<i64>().ok()?))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_math_round_trips() {
        assert_eq!(add_days("2026-11-30", 1).as_deref(), Some("2026-12-01"));
        assert_eq!(add_days("2028-02-28", 1).as_deref(), Some("2028-02-29"));
        assert_eq!(add_days("2026-12-31", 1).as_deref(), Some("2027-01-01"));
        assert_eq!(add_days("not a date", 1), None);
        assert_eq!(days_between("2026-11-30", "2026-12-03"), Some(3));
        assert_eq!(iso(0), "1970-01-01T00:00:00");
        assert_eq!(
            iso(days_from_civil(2026, 11, 30) * 86_400 + 3661),
            "2026-11-30T01:01:01"
        );
    }

    #[test]
    fn parse_iso_handles_offsets_fractions_and_dates() {
        let base = days_from_civil(2026, 11, 30) * 86_400;
        assert_eq!(
            parse_iso("2026-11-30T17:00:00+08:00", 0),
            Some(base + 9 * 3600)
        );
        assert_eq!(
            parse_iso("2026-11-30T09:00:00.123456Z", 0),
            Some(base + 9 * 3600)
        );
        assert_eq!(
            parse_iso("2026-11-30T09:00:00-05:00", 0),
            Some(base + 14 * 3600)
        );
        assert_eq!(
            parse_iso("2026-11-30T17:00", 8 * 3600),
            Some(base + 9 * 3600)
        );
        assert_eq!(parse_iso("2026-11-30", 8 * 3600), Some(base - 8 * 3600));
        assert_eq!(parse_iso("garbage", 0), None);
    }

    #[test]
    fn local_stamp_and_hm() {
        let clock = Local {
            utc: days_from_civil(2026, 11, 30) * 86_400 + 9 * 3600,
            offset: 8 * 3600,
        };
        assert_eq!(clock.stamp(clock.utc), "2026-11-30T17:00:00+08:00");
        assert_eq!(clock.today(), "2026-11-30");
        assert_eq!(clock.minutes_of_day(), 17 * 60);
        assert_eq!(hm("07:30", 0), 450);
        assert_eq!(hm("bad", 99), 99);
    }
}
