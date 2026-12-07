//! Circuit breaker per model: closed → open after repeated 5xx / timeouts
//! / overload, open → half-open after a cool-down, half-open → closed on a
//! successful probe or back to open on a failed one.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BreakerConfig {
    pub failure_threshold: u32,
    pub open_for: Duration,
    pub half_open_probes: u32,
}

impl Default for BreakerConfig {
    fn default() -> Self {
        BreakerConfig {
            failure_threshold: 5,
            open_for: Duration::from_secs(30),
            half_open_probes: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inner {
    Closed { failures: u32 },
    Open { until: Instant },
    HalfOpen { probes: u32 },
}

#[derive(Clone, Debug)]
pub struct CircuitBreaker {
    config: BreakerConfig,
    inner: Inner,
}

impl CircuitBreaker {
    pub fn new(config: BreakerConfig) -> Self {
        CircuitBreaker {
            config,
            inner: Inner::Closed { failures: 0 },
        }
    }

    pub fn state(&self, now: Instant) -> BreakerState {
        match self.inner {
            Inner::Closed { .. } => BreakerState::Closed,
            Inner::Open { until } if now >= until => BreakerState::HalfOpen,
            Inner::Open { .. } => BreakerState::Open,
            Inner::HalfOpen { .. } => BreakerState::HalfOpen,
        }
    }

    /// Whether a call may go out now. In half-open, only a bounded number
    /// of probes are let through until one of them reports back.
    pub fn allow(&mut self, now: Instant) -> bool {
        match self.inner {
            Inner::Closed { .. } => true,
            Inner::Open { until } if now >= until => {
                self.inner = Inner::HalfOpen { probes: 1 };
                true
            }
            Inner::Open { .. } => false,
            Inner::HalfOpen { probes } if probes < self.config.half_open_probes => {
                self.inner = Inner::HalfOpen { probes: probes + 1 };
                true
            }
            Inner::HalfOpen { .. } => false,
        }
    }

    /// Time until the breaker lets a probe through (zero if it would now).
    pub fn retry_in(&self, now: Instant) -> Duration {
        match self.inner {
            Inner::Open { until } => until.saturating_duration_since(now),
            _ => Duration::ZERO,
        }
    }

    pub fn on_success(&mut self) {
        self.inner = Inner::Closed { failures: 0 };
    }

    pub fn on_failure(&mut self, now: Instant) {
        self.inner = match self.inner {
            Inner::Closed { failures } if failures + 1 >= self.config.failure_threshold => {
                Inner::Open {
                    until: now + self.config.open_for,
                }
            }
            Inner::Closed { failures } => Inner::Closed {
                failures: failures + 1,
            },
            Inner::HalfOpen { .. } | Inner::Open { .. } => Inner::Open {
                until: now + self.config.open_for,
            },
        };
    }

    /// An outcome that says nothing about provider health (a 400, a
    /// refusal): frees a half-open probe slot without closing or opening.
    pub fn on_neutral(&mut self) {
        if let Inner::HalfOpen { probes } = self.inner {
            self.inner = Inner::HalfOpen {
                probes: probes.saturating_sub(1),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_after_threshold_probes_half_open_and_recovers() {
        let t0 = Instant::now();
        let mut b = CircuitBreaker::new(BreakerConfig {
            failure_threshold: 3,
            open_for: Duration::from_secs(10),
            half_open_probes: 1,
        });
        for _ in 0..2 {
            assert!(b.allow(t0));
            b.on_failure(t0);
        }
        assert_eq!(b.state(t0), BreakerState::Closed);
        b.on_failure(t0);
        assert_eq!(b.state(t0), BreakerState::Open);
        assert!(!b.allow(t0 + Duration::from_secs(9)));
        assert_eq!(
            b.retry_in(t0 + Duration::from_secs(9)),
            Duration::from_secs(1)
        );
        // Half-open: one probe only.
        let t1 = t0 + Duration::from_secs(10);
        assert!(b.allow(t1));
        assert!(!b.allow(t1));
        // A failed probe reopens.
        b.on_failure(t1);
        assert_eq!(b.state(t1), BreakerState::Open);
        let t2 = t1 + Duration::from_secs(10);
        assert!(b.allow(t2));
        b.on_success();
        assert_eq!(b.state(t2), BreakerState::Closed);
        assert!(b.allow(t2) && b.allow(t2));
    }

    #[test]
    fn success_resets_the_failure_count_and_neutral_frees_a_probe() {
        let t0 = Instant::now();
        let mut b = CircuitBreaker::new(BreakerConfig {
            failure_threshold: 2,
            open_for: Duration::from_secs(1),
            half_open_probes: 1,
        });
        b.on_failure(t0);
        b.on_success();
        b.on_failure(t0);
        assert_eq!(b.state(t0), BreakerState::Closed);
        b.on_failure(t0);
        let t1 = t0 + Duration::from_secs(1);
        assert!(b.allow(t1));
        b.on_neutral();
        assert!(b.allow(t1), "the probe slot was freed");
    }
}
