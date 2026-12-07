//! Rate-limit headers: `retry-after`, `retry-after-ms`, the Anthropic
//! `anthropic-ratelimit-*` family and the OpenAI-style `x-ratelimit-*`
//! family, parsed into one observation the scheduler feeds to its buckets.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One limit window as reported by the provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitWindow {
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    /// Time until the window is fully replenished.
    pub reset_after: Option<Duration>,
}

impl LimitWindow {
    fn is_empty(&self) -> bool {
        self.limit.is_none() && self.remaining.is_none() && self.reset_after.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RateLimitObservation {
    pub requests: Option<LimitWindow>,
    pub input_tokens: Option<LimitWindow>,
    pub output_tokens: Option<LimitWindow>,
    pub retry_after: Option<Duration>,
}

impl RateLimitObservation {
    pub fn is_empty(&self) -> bool {
        self.requests.is_none()
            && self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.retry_after.is_none()
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

/// `retry-after-ms` (milliseconds) wins over `retry-after` (seconds, or an
/// HTTP date which is ignored as untrusted clock data).
pub fn retry_after(headers: &[(String, String)]) -> Option<Duration> {
    if let Some(ms) = header(headers, "retry-after-ms").and_then(|v| v.parse::<f64>().ok()) {
        return (ms.is_finite() && ms >= 0.0).then(|| Duration::from_secs_f64(ms / 1000.0));
    }
    let secs = header(headers, "retry-after").and_then(|v| v.parse::<f64>().ok())?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

/// Parses rate-limit headers from any provider; unknown families are ignored.
pub fn parse_headers(
    headers: &[(String, String)],
    now: SystemTime,
) -> Option<RateLimitObservation> {
    let num = |name: &str| header(headers, name).and_then(|v| v.parse::<u64>().ok());
    let anthropic = |family: &str| {
        let w = LimitWindow {
            limit: num(&format!("anthropic-ratelimit-{family}-limit")),
            remaining: num(&format!("anthropic-ratelimit-{family}-remaining")),
            reset_after: header(headers, &format!("anthropic-ratelimit-{family}-reset"))
                .and_then(parse_rfc3339)
                .map(|at| at.duration_since(now).unwrap_or_default()),
        };
        (!w.is_empty()).then_some(w)
    };
    let openai = |family: &str| {
        let w = LimitWindow {
            limit: num(&format!("x-ratelimit-limit-{family}")),
            remaining: num(&format!("x-ratelimit-remaining-{family}")),
            reset_after: header(headers, &format!("x-ratelimit-reset-{family}"))
                .and_then(parse_go_duration),
        };
        (!w.is_empty()).then_some(w)
    };
    let obs = RateLimitObservation {
        requests: anthropic("requests").or_else(|| openai("requests")),
        input_tokens: anthropic("input-tokens").or_else(|| openai("tokens")),
        output_tokens: anthropic("output-tokens"),
        retry_after: retry_after(headers),
    };
    (!obs.is_empty()).then_some(obs)
}

/// Durations like `1s`, `6m0s`, `20ms`, `1h2m3.5s`.
pub fn parse_go_duration(text: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let value: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let factor = match &rest[..unit_len] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 0.001,
            "us" | "µs" => 0.000_001,
            "ns" => 0.000_000_001,
            _ => return None,
        };
        total += value * factor;
        rest = &rest[unit_len..];
    }
    total.is_finite().then(|| Duration::from_secs_f64(total))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`].
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `2026-10-30T12:00:05Z` or with an offset / fraction. Returns `None` for
/// anything else.
pub fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let b = text.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ')
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| text.get(r)?.parse::<u32>().ok();
    let (y, mo, d, h, mi, s) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos = 0u32;
    if let Some(frac) = rest.strip_prefix('.') {
        let len = frac
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(frac.len());
        if len == 0 {
            return None;
        }
        let digits = &frac[..len.min(9)];
        nanos = digits.parse::<u32>().ok()? * 10u32.pow(9 - digits.len() as u32);
        rest = &frac[len..];
    }
    let offset: i64 = match rest {
        "Z" | "z" => 0,
        _ if rest.len() == 6
            && (rest.starts_with('+') || rest.starts_with('-'))
            && &rest[3..4] == ":" =>
        {
            let oh: i64 = rest[1..3].parse().ok()?;
            let om: i64 = rest[4..6].parse().ok()?;
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            sign * (oh * 3600 + om * 60)
        }
        _ => return None,
    };
    let secs = days_from_civil(i64::from(y), mo, d) * 86_400
        + i64::from(h) * 3600
        + i64::from(mi) * 60
        + i64::from(s)
        - offset;
    let secs = u64::try_from(secs).ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn parses_anthropic_headers() {
        let now = parse_rfc3339("2026-10-30T12:00:00Z").unwrap();
        let obs = parse_headers(
            &h(&[
                ("anthropic-ratelimit-requests-limit", "50"),
                ("anthropic-ratelimit-requests-remaining", "49"),
                ("anthropic-ratelimit-requests-reset", "2026-10-30T12:00:01Z"),
                ("anthropic-ratelimit-input-tokens-limit", "50000"),
                ("anthropic-ratelimit-input-tokens-remaining", "1000"),
                (
                    "anthropic-ratelimit-input-tokens-reset",
                    "2026-10-30T12:00:30.5Z",
                ),
                ("anthropic-ratelimit-output-tokens-limit", "10000"),
                ("Retry-After", "7"),
            ]),
            now,
        )
        .unwrap();
        assert_eq!(obs.requests.unwrap().limit, Some(50));
        assert_eq!(
            obs.requests.unwrap().reset_after,
            Some(Duration::from_secs(1))
        );
        assert_eq!(obs.input_tokens.unwrap().remaining, Some(1000));
        assert_eq!(
            obs.input_tokens.unwrap().reset_after,
            Some(Duration::from_millis(30_500))
        );
        assert_eq!(obs.output_tokens.unwrap().limit, Some(10_000));
        assert_eq!(obs.retry_after, Some(Duration::from_secs(7)));
    }

    #[test]
    fn parses_openai_headers_and_retry_after_ms() {
        let obs = parse_headers(
            &h(&[
                ("x-ratelimit-limit-requests", "500"),
                ("x-ratelimit-remaining-tokens", "12"),
                ("x-ratelimit-reset-tokens", "6m0s"),
                ("retry-after-ms", "250"),
                ("retry-after", "9"),
            ]),
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(obs.requests.unwrap().limit, Some(500));
        assert_eq!(
            obs.input_tokens.unwrap().reset_after,
            Some(Duration::from_secs(360))
        );
        assert_eq!(obs.retry_after, Some(Duration::from_millis(250)));
        assert!(parse_headers(&h(&[("content-type", "x")]), SystemTime::now()).is_none());
    }

    #[test]
    fn rfc3339_and_civil_dates_round_trip() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(UNIX_EPOCH));
        let t = parse_rfc3339("2015-08-30T12:36:00+01:00").unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_440_934_560
        );
        assert!(parse_rfc3339("2015-13-30T12:36:00Z").is_none());
        assert!(parse_rfc3339("yesterday").is_none());
        for days in [-1000, 0, 1, 59, 60, 365, 11_000, 20_756, 100_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(
            parse_go_duration("1h2m3.5s"),
            Some(Duration::from_secs_f64(3723.5))
        );
        assert_eq!(parse_go_duration("20ms"), Some(Duration::from_millis(20)));
        assert_eq!(parse_go_duration("abc"), None);
    }
}
