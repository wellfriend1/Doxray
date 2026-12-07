//! Retry policy (architecture §7.2, plan §5.4):
//! - rate limit, overload, 5xx, timeouts and network errors: jittered
//!   exponential backoff honouring `retry-after` up to 60 s, at most 3 retries;
//! - invalid JSON or schema mismatch: one retry with the parse error appended;
//! - truncation: one retry with double the output budget;
//! - refusal: no retry (the caller escalates to the next model).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_transient_retries: u32,
    pub base_delay: Duration,
    pub max_backoff: Duration,
    pub max_retry_after: Duration,
    pub output_repair_retries: u32,
    pub truncation_retries: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_transient_retries: 3,
            base_delay: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
            max_retry_after: Duration::from_secs(60),
            output_repair_retries: 1,
            truncation_retries: 1,
        }
    }
}

impl RetryPolicy {
    /// Wait before transient retry number `attempt` (0-based). A server
    /// `retry-after` wins (capped at `max_retry_after`); otherwise
    /// `base * 2^attempt`, capped, scaled by a jitter in [0.5, 1.0).
    pub fn backoff(
        &self,
        attempt: u32,
        retry_after: Option<Duration>,
        jitter_unit: f64,
    ) -> Duration {
        if let Some(wait) = retry_after {
            return wait.min(self.max_retry_after);
        }
        let exp = self
            .base_delay
            .saturating_mul(1u32 << attempt.min(16))
            .min(self.max_backoff);
        exp.mul_f64(0.5 + 0.5 * jitter_unit.clamp(0.0, 1.0))
    }
}

static JITTER_STATE: AtomicU64 = AtomicU64::new(0);

/// A value in [0, 1) from a process-wide xorshift seeded by the clock.
/// Jitter only spreads retries; it needs no cryptographic quality.
pub fn jitter_unit() -> f64 {
    let mut x = JITTER_STATE.load(Ordering::Relaxed);
    if x == 0 {
        x = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
            | 1;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    JITTER_STATE.store(x, Ordering::Relaxed);
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// The text appended to the user message for the one output repair retry.
pub fn repair_note(detail: &str) -> String {
    format!(
        "Your previous reply could not be used: {detail}. Reply again with only JSON that matches the required schema."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_caps_and_honours_retry_after() {
        let p = RetryPolicy::default();
        assert_eq!(p.backoff(0, None, 1.0), Duration::from_millis(500));
        assert_eq!(p.backoff(0, None, 0.0), Duration::from_millis(250));
        assert_eq!(p.backoff(2, None, 0.0), Duration::from_millis(1000));
        assert_eq!(
            p.backoff(30, None, 0.999_999),
            Duration::from_secs(30).mul_f64(0.5 + 0.5 * 0.999_999)
        );
        assert_eq!(
            p.backoff(0, Some(Duration::from_secs(7)), 0.3),
            Duration::from_secs(7)
        );
        assert_eq!(
            p.backoff(0, Some(Duration::from_secs(600)), 0.3),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn jitter_stays_in_range() {
        for _ in 0..10_000 {
            let j = jitter_unit();
            assert!((0.0..1.0).contains(&j));
        }
    }
}
