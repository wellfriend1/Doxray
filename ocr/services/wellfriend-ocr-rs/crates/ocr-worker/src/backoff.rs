//! Waiting: the idle backoff of the lease loop and the retry delay of a
//! task whose provider is unavailable.

use std::time::Duration;

/// Exponential idle backoff: an empty queue waits `min`, then twice as long
/// each time up to `max`; any work resets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(min: Duration, max: Duration) -> Self {
        let min = min.max(Duration::from_millis(1));
        Backoff {
            min,
            max: max.max(min),
            next: min,
        }
    }

    /// The wait after one more empty poll.
    pub fn idle(&mut self) -> Duration {
        let wait = self.next;
        self.next = (self.next * 2).min(self.max);
        wait
    }

    pub fn reset(&mut self) {
        self.next = self.min;
    }
}

/// The delay before attempt `attempt + 1` of a task: `base` doubled per
/// attempt already made, capped, and never shorter than a provider's
/// `retry-after`.
pub fn retry_delay(
    base: Duration,
    attempt: i64,
    cap: Duration,
    retry_after: Option<Duration>,
) -> Duration {
    let doublings = u32::try_from(attempt.saturating_sub(1).clamp(0, 16)).unwrap_or(16);
    let delay = base.saturating_mul(1 << doublings).min(cap);
    retry_after.map_or(delay, |wait| delay.max(wait.min(cap)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_waits_double_up_to_the_cap_and_reset_on_work() {
        let mut b = Backoff::new(Duration::from_millis(500), Duration::from_secs(4));
        let waits: Vec<u128> = (0..6).map(|_| b.idle().as_millis()).collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 4000, 4000]);
        b.reset();
        assert_eq!(b.idle(), Duration::from_millis(500));
        let mut degenerate = Backoff::new(Duration::ZERO, Duration::ZERO);
        assert_eq!(
            degenerate.idle(),
            Duration::from_millis(1),
            "never a busy loop"
        );
    }

    #[test]
    fn retry_delays_grow_per_attempt_and_honour_retry_after() {
        let base = Duration::from_secs(60);
        let cap = Duration::from_secs(600);
        let delays: Vec<u64> = (1..=6)
            .map(|a| retry_delay(base, a, cap, None).as_secs())
            .collect();
        assert_eq!(delays, [60, 120, 240, 480, 600, 600]);
        assert_eq!(
            retry_delay(base, 1, cap, Some(Duration::from_secs(90))).as_secs(),
            90
        );
        assert_eq!(
            retry_delay(base, 1, cap, Some(Duration::from_secs(9_000))).as_secs(),
            600
        );
        assert_eq!(retry_delay(base, 0, cap, None).as_secs(), 60);
    }
}
