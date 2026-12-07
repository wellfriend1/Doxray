//! Per-model token buckets for requests, input tokens and output tokens per
//! minute. Callers reserve before a call and settle with the real usage
//! afterwards; provider headers correct the buckets when they arrive.

use std::time::{Duration, Instant};

use crate::ratelimit::{LimitWindow, RateLimitObservation};

#[derive(Clone, Debug)]
pub struct TokenBucket {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    /// A full bucket allowing `limit` units per minute.
    pub fn per_minute(limit: u64, now: Instant) -> Self {
        let capacity = limit.max(1) as f64;
        TokenBucket {
            capacity,
            tokens: capacity,
            refill_per_sec: capacity / 60.0,
            last: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        self.last = self.last.max(now);
    }

    pub fn capacity(&self) -> u64 {
        self.capacity as u64
    }

    pub fn available(&mut self, now: Instant) -> f64 {
        self.refill(now);
        self.tokens
    }

    /// How long until `n` units are available (zero if they are now).
    /// Requests larger than the capacity wait for a full bucket.
    pub fn wait_for(&mut self, n: u64, now: Instant) -> Duration {
        self.refill(now);
        let need = (n as f64).min(self.capacity);
        if self.tokens >= need {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((need - self.tokens) / self.refill_per_sec)
        }
    }

    /// Takes `n` units (may go negative: debt is repaid by refill).
    pub fn take(&mut self, n: u64, now: Instant) {
        self.refill(now);
        self.tokens -= n as f64;
    }

    /// Returns unused units, never above capacity.
    pub fn give_back(&mut self, n: u64, now: Instant) {
        self.refill(now);
        self.tokens = (self.tokens + n as f64).min(self.capacity);
    }

    /// Applies a provider-reported window: the limit becomes the capacity
    /// and the bucket never holds more than the provider says remains.
    pub fn observe(&mut self, window: &LimitWindow, now: Instant) {
        self.refill(now);
        if let Some(limit) = window.limit.filter(|l| *l > 0) {
            self.capacity = limit as f64;
            self.refill_per_sec = self.capacity / 60.0;
            self.tokens = self.tokens.min(self.capacity);
        }
        if let Some(remaining) = window.remaining {
            self.tokens = self.tokens.min(remaining as f64);
        }
    }
}

/// What a call reserved, to settle once usage is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub input: u64,
    pub output: u64,
}

#[derive(Clone, Debug)]
pub struct RateBuckets {
    pub requests: TokenBucket,
    pub input: TokenBucket,
    pub output: TokenBucket,
    blocked_until: Option<Instant>,
}

impl RateBuckets {
    pub fn new(rpm: u64, input_tpm: u64, output_tpm: u64, now: Instant) -> Self {
        RateBuckets {
            requests: TokenBucket::per_minute(rpm, now),
            input: TokenBucket::per_minute(input_tpm, now),
            output: TokenBucket::per_minute(output_tpm, now),
            blocked_until: None,
        }
    }

    /// Reserves one request and the estimated tokens, all or nothing.
    /// `Err(wait)` says how long to wait before trying again.
    pub fn try_reserve(
        &mut self,
        input: u64,
        output: u64,
        now: Instant,
    ) -> Result<Reservation, Duration> {
        if let Some(until) = self.blocked_until {
            if until > now {
                return Err(until - now);
            }
            self.blocked_until = None;
        }
        let wait = self
            .requests
            .wait_for(1, now)
            .max(self.input.wait_for(input, now))
            .max(self.output.wait_for(output, now));
        if !wait.is_zero() {
            return Err(wait);
        }
        self.requests.take(1, now);
        self.input.take(input, now);
        self.output.take(output, now);
        Ok(Reservation { input, output })
    }

    /// Replaces the estimate with real usage (refund or extra debt).
    pub fn settle(&mut self, r: Reservation, actual_input: u64, actual_output: u64, now: Instant) {
        for (bucket, reserved, actual) in [
            (&mut self.input, r.input, actual_input),
            (&mut self.output, r.output, actual_output),
        ] {
            if actual < reserved {
                bucket.give_back(reserved - actual, now);
            } else {
                bucket.take(actual - reserved, now);
            }
        }
    }

    /// Feeds response headers in; `retry-after` pauses the model.
    pub fn observe(&mut self, obs: &RateLimitObservation, now: Instant) {
        if let Some(w) = &obs.requests {
            self.requests.observe(w, now);
        }
        if let Some(w) = &obs.input_tokens {
            self.input.observe(w, now);
        }
        if let Some(w) = &obs.output_tokens {
            self.output.observe(w, now);
        }
        if let Some(wait) = obs.retry_after {
            let until = now + wait.min(Duration::from_secs(60));
            self.blocked_until = Some(self.blocked_until.map_or(until, |b| b.max(until)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_refills_linearly_and_never_exceeds_capacity() {
        let t0 = Instant::now();
        let mut b = TokenBucket::per_minute(60, t0);
        assert_eq!(b.wait_for(60, t0), Duration::ZERO);
        b.take(60, t0);
        assert_eq!(b.wait_for(1, t0), Duration::from_secs(1));
        assert!((b.available(t0 + Duration::from_secs(30)) - 30.0).abs() < 1e-6);
        assert!((b.available(t0 + Duration::from_secs(600)) - 60.0).abs() < 1e-6);
        // A request larger than the capacity waits for a full bucket, not forever.
        b.take(60, t0 + Duration::from_secs(600));
        assert_eq!(
            b.wait_for(1_000, t0 + Duration::from_secs(600)),
            Duration::from_secs(60)
        );
    }

    /// Property: over any sequence of reservations, what was granted within
    /// a window of T seconds never exceeds capacity + rate * T.
    #[test]
    fn grants_never_exceed_the_rate_over_any_schedule() {
        let t0 = Instant::now();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..50 {
            let limit = 10 + rnd() % 500;
            let mut b = TokenBucket::per_minute(limit, t0);
            let mut now = t0;
            let mut granted = 0u64;
            for _ in 0..500 {
                now += Duration::from_millis(rnd() % 400);
                let n = 1 + rnd() % (limit / 4 + 1);
                if b.wait_for(n, now).is_zero() {
                    b.take(n, now);
                    granted += n;
                }
            }
            let secs = now.duration_since(t0).as_secs_f64();
            let bound = limit as f64 + limit as f64 / 60.0 * secs;
            assert!(
                granted as f64 <= bound + 1e-6,
                "granted {granted} > bound {bound}"
            );
        }
    }

    #[test]
    fn buckets_reserve_atomically_settle_and_observe_headers() {
        let t0 = Instant::now();
        let mut rb = RateBuckets::new(2, 1_000, 100, t0);
        let r = rb.try_reserve(600, 50, t0).unwrap();
        // Not enough input tokens: nothing is taken.
        let wait = rb.try_reserve(600, 10, t0).unwrap_err();
        assert!(wait > Duration::ZERO);
        assert!((rb.requests.available(t0) - 1.0).abs() < 1e-6);
        rb.settle(r, 100, 20, t0);
        assert!((rb.input.available(t0) - 900.0).abs() < 1e-6);
        assert!((rb.output.available(t0) - 80.0).abs() < 1e-6);
        rb.observe(
            &RateLimitObservation {
                input_tokens: Some(LimitWindow {
                    limit: Some(500),
                    remaining: Some(10),
                    reset_after: None,
                }),
                retry_after: Some(Duration::from_secs(5)),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(rb.input.capacity(), 500);
        assert_eq!(
            rb.try_reserve(1, 1, t0).unwrap_err(),
            Duration::from_secs(5)
        );
        assert!(rb.try_reserve(1, 1, t0 + Duration::from_secs(5)).is_ok());
    }
}
