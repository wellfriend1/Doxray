//! AIMD concurrency limiter: halve the in-flight limit on 429 / 529 /
//! overloaded, add one after a full window of successes (a window is
//! `limit` successes in a row).

use std::sync::Mutex;

use tokio::sync::Notify;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AimdState {
    pub limit: u32,
    pub min: u32,
    pub max: u32,
    pub in_flight: u32,
    successes: u32,
}

impl AimdState {
    pub fn new(initial: u32, min: u32, max: u32) -> Self {
        let min = min.max(1);
        let max = max.max(min);
        AimdState {
            limit: initial.clamp(min, max),
            min,
            max,
            in_flight: 0,
            successes: 0,
        }
    }

    pub fn try_acquire(&mut self) -> bool {
        if self.in_flight < self.limit {
            self.in_flight += 1;
            true
        } else {
            false
        }
    }

    pub fn release(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    pub fn on_success(&mut self) {
        self.successes += 1;
        if self.successes >= self.limit {
            self.limit = (self.limit + 1).min(self.max);
            self.successes = 0;
        }
    }

    pub fn on_overload(&mut self) {
        self.limit = (self.limit / 2).max(self.min);
        self.successes = 0;
    }
}

pub struct AimdLimiter {
    state: Mutex<AimdState>,
    notify: Notify,
}

/// Releases its slot when dropped.
pub struct AimdPermit<'a> {
    limiter: &'a AimdLimiter,
}

impl Drop for AimdPermit<'_> {
    fn drop(&mut self) {
        self.limiter.state.lock().unwrap().release();
        self.limiter.notify.notify_waiters();
    }
}

impl AimdLimiter {
    pub fn new(initial: u32, min: u32, max: u32) -> Self {
        AimdLimiter {
            state: Mutex::new(AimdState::new(initial, min, max)),
            notify: Notify::new(),
        }
    }

    pub async fn acquire(&self) -> AimdPermit<'_> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.state.lock().unwrap().try_acquire() {
                return AimdPermit { limiter: self };
            }
            notified.await;
        }
    }

    pub fn on_success(&self) {
        self.state.lock().unwrap().on_success();
        self.notify.notify_waiters();
    }

    pub fn on_overload(&self) {
        self.state.lock().unwrap().on_overload();
    }

    pub fn snapshot(&self) -> AimdState {
        self.state.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_on_overload_and_grows_by_one_per_window() {
        let mut s = AimdState::new(16, 1, 32);
        s.on_overload();
        assert_eq!(s.limit, 8);
        for _ in 0..7 {
            s.on_success();
        }
        assert_eq!(s.limit, 8);
        s.on_success();
        assert_eq!(s.limit, 9);
        for _ in 0..10 {
            s.on_overload();
        }
        assert_eq!(s.limit, 1, "never below min");
        for _ in 0..10_000 {
            s.on_success();
        }
        assert_eq!(s.limit, 32, "never above max");
    }

    /// Property: in-flight never exceeds the limit that was in force when
    /// each slot was granted, under any interleaving.
    #[test]
    fn in_flight_respects_limit_under_random_schedules() {
        let mut seed = 42u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as u32
        };
        let mut s = AimdState::new(4, 1, 10);
        for _ in 0..10_000 {
            match rnd() % 4 {
                0 | 1 => {
                    let before = s.in_flight;
                    if s.try_acquire() {
                        assert!(before < s.limit);
                    }
                }
                2 => {
                    s.release();
                    s.on_success();
                }
                _ => {
                    s.release();
                    s.on_overload();
                }
            }
            assert!(s.limit >= 1 && s.limit <= 10);
        }
    }

    #[tokio::test]
    async fn waiters_proceed_when_a_permit_drops() {
        let limiter = std::sync::Arc::new(AimdLimiter::new(1, 1, 1));
        let p = limiter.acquire().await;
        let l2 = limiter.clone();
        let waiter = tokio::spawn(async move {
            let _p = l2.acquire().await;
            true
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        drop(p);
        assert!(waiter.await.unwrap());
    }
}
