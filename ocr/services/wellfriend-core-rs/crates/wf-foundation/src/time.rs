//! Prisma `DateTime` columns are `timestamp(3) without time zone` holding UTC.
//! Rust reads and writes them as naive UTC with millisecond precision, the
//! precision Prisma writes, and renders them like JavaScript `toISOString()`.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

pub fn now() -> NaiveDateTime {
    truncate_millis(Utc::now().naive_utc())
}

pub fn truncate_millis(value: NaiveDateTime) -> NaiveDateTime {
    value
        .with_nanosecond(value.nanosecond() / 1_000_000 * 1_000_000)
        .expect("a truncated nanosecond is always valid")
}

/// JavaScript `Date.prototype.toISOString()` (always UTC, three fraction digits).
pub fn iso(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn iso_opt(value: Option<NaiveDateTime>) -> Option<String> {
    value.map(iso)
}

pub fn to_utc(value: NaiveDateTime) -> DateTime<Utc> {
    Utc.from_utc_datetime(&value)
}

/// `addDaysUtc`.
pub fn add_days(value: NaiveDateTime, days: i64) -> NaiveDateTime {
    value + chrono::Duration::days(days)
}

/// `commercialPeriodEnd(start, interval)`: the same day of the month one month
/// (or twelve) later, clamped to the target month's last day, preserving the
/// time of day. This is the JavaScript `setUTCDate(1)`/`setUTCMonth` sequence.
pub fn commercial_period_end(start: NaiveDateTime, months: u32) -> NaiveDateTime {
    let total = start.year() * 12 + start.month0() as i32 + months as i32;
    let year = total.div_euclid(12);
    let month0 = total.rem_euclid(12) as u32;
    let first_of_next = if month0 == 11 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month0 + 2, 1)
    };
    let last_day = first_of_next
        .expect("valid month")
        .pred_opt()
        .expect("valid day")
        .day();
    let day = start.day().min(last_day);
    NaiveDate::from_ymd_opt(year, month0 + 1, day)
        .expect("clamped day is valid")
        .and_time(start.time())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.3f").unwrap()
    }

    #[test]
    fn iso_matches_javascript() {
        assert_eq!(
            iso(at("2026-01-02T03:04:05.006")),
            "2026-01-02T03:04:05.006Z"
        );
    }

    #[test]
    fn period_end_clamps_to_month_end() {
        assert_eq!(
            commercial_period_end(at("2026-01-31T10:00:00.000"), 1),
            at("2026-02-28T10:00:00.000")
        );
        assert_eq!(
            commercial_period_end(at("2024-01-31T10:00:00.000"), 1),
            at("2024-02-29T10:00:00.000")
        );
        assert_eq!(
            commercial_period_end(at("2026-12-15T00:00:00.000"), 1),
            at("2027-01-15T00:00:00.000")
        );
        assert_eq!(
            commercial_period_end(at("2024-02-29T00:00:00.000"), 12),
            at("2025-02-28T00:00:00.000")
        );
    }
}
