//! Scheduler and reliability (plan §5.4): token buckets, AIMD concurrency,
//! circuit breaker, retry policy, tenant fairness, cost guard and the
//! response cache. The engine (`crate::engine`) wires them together.

pub mod aimd;
pub mod breaker;
pub mod cache;
pub mod cost;
pub mod fairness;
pub mod retry;
pub mod token_bucket;

pub use aimd::{AimdLimiter, AimdPermit, AimdState};
pub use breaker::{BreakerConfig, BreakerState, CircuitBreaker};
pub use cache::{CacheKey, LruResponseCache, ResponseCache};
pub use cost::{CostGuard, CostSnapshot};
pub use fairness::{DrrQueue, FairQueue};
pub use retry::{RetryPolicy, jitter_unit, repair_note};
pub use token_bucket::{RateBuckets, Reservation, TokenBucket};
