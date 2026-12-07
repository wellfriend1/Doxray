//! Best-effort Redis access, with the TypeScript semantics: a cache failure is
//! logged and never becomes an authorization decision, except where a caller
//! explicitly asks a throttle to fail closed.
//!
//! Like the ioredis client TypeScript uses, the connection is (re)established
//! on demand: a Redis outage at start-up or later does not disable the cache
//! for the life of the process. Failed attempts are retried at most once per
//! `RECONNECT_BACKOFF`, so an outage does not add a connect timeout to every
//! request.
//!
//! Rust never writes the TypeScript `user:{id}` profile cache (its JSON is a
//! Prisma `User` serialisation that TypeScript readers trust). It only
//! deletes that key after changing a user row, exactly where TypeScript does.

use std::sync::Arc;
use std::time::{Duration, Instant};

use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use tokio::sync::Mutex;

const COMMAND_TIMEOUT: Duration = Duration::from_millis(500);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Slot {
    connection: Option<ConnectionManager>,
    last_failure: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct Cache {
    client: Option<redis::Client>,
    slot: Arc<Mutex<Slot>>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("configured", &self.client.is_some())
            .finish()
    }
}

/// `throttleAuthAttempt` result (`src/lib/auth-throttle.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleResult {
    pub allowed: bool,
    pub retry_after: i64,
    pub reason: ThrottleReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleReason {
    Allowed,
    Limited,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Invalid throttle policy.")]
pub struct InvalidThrottlePolicy;

/// A cache command that did not complete (no connection, timeout or error).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("The cache is unavailable.")]
pub struct CacheUnavailable;

/// The profile cache key `clearUserCache` drops.
pub fn user_key(user_id: &str) -> String {
    format!("user:{user_id}")
}

// Admission and expiry are one operation across all application replicas.
// Repair a legacy counter without TTL without extending a healthy window.
/// `shared/limits/lua/sliding_window.lua`, the script TypeScript inlines.
const SLIDING_WINDOW_SCRIPT: &str =
    include_str!("../../../../../shared/limits/lua/sliding_window.lua");

const THROTTLE_SCRIPT: &str = r"
local count = redis.call('INCR', KEYS[1])
local ttl = redis.call('TTL', KEYS[1])
if ttl < 0 then
  redis.call('EXPIRE', KEYS[1], ARGV[1])
  ttl = tonumber(ARGV[1])
end
return {count, ttl}
";

impl Cache {
    /// Prepares the client. No connection is made until the first command.
    pub async fn connect(url: Option<&str>) -> Self {
        let Some(url) = url else {
            return Self::default();
        };
        match redis::Client::open(url) {
            Ok(client) => {
                let cache = Self {
                    client: Some(client),
                    slot: Arc::default(),
                };
                if cache.connection().await.is_none() {
                    tracing::warn!("redis unavailable at start-up; it will be retried on demand");
                }
                cache
            }
            Err(error) => {
                tracing::warn!(error = %error, "invalid REDIS_URL; cache operations are skipped");
                Self::default()
            }
        }
    }

    pub fn disabled() -> Self {
        Self::default()
    }

    async fn connection(&self) -> Option<ConnectionManager> {
        let client = self.client.as_ref()?;
        let mut slot = self.slot.lock().await;
        if let Some(connection) = &slot.connection {
            return Some(connection.clone());
        }
        if slot
            .last_failure
            .is_some_and(|at| at.elapsed() < RECONNECT_BACKOFF)
        {
            return None;
        }
        match tokio::time::timeout(CONNECT_TIMEOUT, ConnectionManager::new(client.clone())).await {
            Ok(Ok(connection)) => {
                slot.connection = Some(connection.clone());
                slot.last_failure = None;
                Some(connection)
            }
            _ => {
                slot.last_failure = Some(Instant::now());
                None
            }
        }
    }

    pub async fn exists(&self, key: &str) -> Option<bool> {
        let mut connection = self.connection().await?;
        match tokio::time::timeout(COMMAND_TIMEOUT, connection.exists::<_, bool>(key)).await {
            Ok(Ok(value)) => Some(value),
            _ => None,
        }
    }

    pub async fn set_ex(&self, key: &str, value: &str, seconds: u64) {
        let Some(mut connection) = self.connection().await else {
            return;
        };
        if !matches!(
            tokio::time::timeout(
                COMMAND_TIMEOUT,
                connection.set_ex::<_, _, ()>(key, value, seconds)
            )
            .await,
            Ok(Ok(()))
        ) {
            tracing::warn!(
                key_class = key.split(':').next().unwrap_or(""),
                "redis set skipped"
            );
        }
    }

    pub async fn delete(&self, key: &str) {
        if self.try_delete(key).await.is_err() {
            tracing::warn!(
                key_class = key.split(':').next().unwrap_or(""),
                "redis delete skipped"
            );
        }
    }

    /// `await redis.del(key)` where the caller observes the failure (ioredis
    /// rejects when Redis is unavailable or not configured).
    pub async fn try_delete(&self, key: &str) -> Result<(), CacheUnavailable> {
        let mut connection = self.connection().await.ok_or(CacheUnavailable)?;
        match tokio::time::timeout(COMMAND_TIMEOUT, connection.del::<_, ()>(key)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(CacheUnavailable),
        }
    }

    /// `clearUserCache` / `clearSubscriptionUserCache`.
    pub async fn clear_user(&self, user_id: &str) {
        self.delete(&user_key(user_id)).await;
    }

    /// The `redis.del("user:<id>")` of `clearUserCache`, checked.
    pub async fn try_clear_user(&self, user_id: &str) -> Result<(), CacheUnavailable> {
        self.try_delete(&user_key(user_id)).await
    }

    /// The Next.js cache handler's tag invalidation (`cache-handler.cjs`
    /// `revalidateTag`): one script call per tag, in one pipeline, with the
    /// current time in milliseconds (see `next_cache`).
    pub async fn invalidate_next_cache_tags(
        &self,
        tags: &[String],
    ) -> Result<(), CacheUnavailable> {
        let mut connection = self.connection().await.ok_or(CacheUnavailable)?;
        let at = chrono::Utc::now().timestamp_millis().to_string();
        let mut pipeline = redis::pipe();
        for tag in tags {
            pipeline
                .cmd("EVAL")
                .arg(crate::next_cache::TAG_SCRIPT)
                .arg(1)
                .arg(crate::next_cache::tag_key(tag))
                .arg(&at)
                .arg(crate::next_cache::TAG_TTL_SECONDS.to_string())
                .ignore();
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, pipeline.query_async::<()>(&mut connection))
            .await
        {
            Ok(Ok(())) => Ok(()),
            _ => Err(CacheUnavailable),
        }
    }

    /// Publishes a message; `None` when Redis is unavailable.
    pub async fn publish(&self, channel: &str, message: &str) -> Option<i64> {
        let mut connection = self.connection().await?;
        match tokio::time::timeout(
            COMMAND_TIMEOUT,
            connection.publish::<_, _, i64>(channel, message),
        )
        .await
        {
            Ok(Ok(receivers)) => Some(receivers),
            _ => None,
        }
    }

    /// `throttleAuthAttempt({ key, limit, windowSeconds, failClosed })`: the
    /// same `auth:throttle:<key>` counter and script, so a window is shared
    /// with the TypeScript runtime. Policy validation errors are returned, as
    /// TypeScript throws them.
    pub async fn throttle(
        &self,
        key: &str,
        limit: i64,
        window_seconds: i64,
        fail_closed: bool,
    ) -> Result<ThrottleResult, InvalidThrottlePolicy> {
        if key.is_empty()
            || key.encode_utf16().count() > 512
            || !(1..=9_007_199_254_740_991).contains(&limit)
            || !(1..=2_592_000).contains(&window_seconds)
        {
            return Err(InvalidThrottlePolicy);
        }
        let redis_key = format!("auth:throttle:{key}");
        // `WELLFRIEND_RATE_LIMIT_ALGORITHM=sliding-window` selects the shared
        // sliding window under `auth:throttle:sw:<key>`, seeded from the fixed
        // counter; policies whose limit x window exceeds 2^50 keep the fixed
        // window, as in TypeScript.
        let sliding = std::env::var("WELLFRIEND_RATE_LIMIT_ALGORITHM")
            .is_ok_and(|value| value.trim() == "sliding-window")
            && i128::from(limit) * i128::from(window_seconds) * 1000 <= 1_i128 << 50;
        if sliding {
            let decided = match self.connection().await {
                Some(mut connection) => {
                    let script = redis::Script::new(SLIDING_WINDOW_SCRIPT);
                    let mut invocation = script.key(format!("auth:throttle:sw:{key}"));
                    invocation
                        .key(&redis_key)
                        .arg(limit)
                        .arg(window_seconds * 1000)
                        .arg(1)
                        .arg("");
                    match tokio::time::timeout(
                        COMMAND_TIMEOUT * 4,
                        invocation.invoke_async::<Vec<i64>>(&mut connection),
                    )
                    .await
                    {
                        Ok(Ok(values))
                            if values.len() == 4
                                && (values[0] == 0 || values[0] == 1)
                                && values[1] >= 0 =>
                        {
                            Some(if values[0] == 1 {
                                ThrottleResult {
                                    allowed: true,
                                    retry_after: 0,
                                    reason: ThrottleReason::Allowed,
                                }
                            } else {
                                ThrottleResult {
                                    allowed: false,
                                    retry_after: ((values[1] + 999) / 1000).max(1),
                                    reason: ThrottleReason::Limited,
                                }
                            })
                        }
                        _ => None,
                    }
                }
                None => None,
            };
            return Ok(decided.unwrap_or_else(|| unavailable(window_seconds, fail_closed)));
        }
        let counted = match self.connection().await {
            Some(mut connection) => {
                let script = redis::Script::new(THROTTLE_SCRIPT);
                let mut invocation = script.key(&redis_key);
                invocation.arg(window_seconds);
                match tokio::time::timeout(
                    COMMAND_TIMEOUT * 4,
                    invocation.invoke_async::<Vec<i64>>(&mut connection),
                )
                .await
                {
                    Ok(Ok(values)) if values.len() == 2 && values[0] >= 1 && values[1] >= 0 => {
                        Some((values[0], values[1]))
                    }
                    _ => None,
                }
            }
            None => None,
        };
        Ok(match counted {
            Some((count, ttl)) if count > limit => ThrottleResult {
                allowed: false,
                retry_after: ttl.max(1),
                reason: ThrottleReason::Limited,
            },
            Some(_) => ThrottleResult {
                allowed: true,
                retry_after: 0,
                reason: ThrottleReason::Allowed,
            },
            None => unavailable(window_seconds, fail_closed),
        })
    }
}

/// The failure mode of `throttleAuthAttempt` when Redis cannot answer.
fn unavailable(window_seconds: i64, fail_closed: bool) -> ThrottleResult {
    if fail_closed {
        ThrottleResult {
            allowed: false,
            retry_after: window_seconds.clamp(1, 60),
            reason: ThrottleReason::Unavailable,
        }
    } else {
        ThrottleResult {
            allowed: true,
            retry_after: 0,
            reason: ThrottleReason::Allowed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_sliding_window_counts_under_its_own_key_when_selected() {
        let Ok(url) = std::env::var("WF_CORE_TEST_REDIS_URL") else {
            return;
        };
        let cache = Cache::connect(Some(&url)).await;
        // SAFETY: only this test reads the algorithm selection in this binary.
        unsafe { std::env::set_var("WELLFRIEND_RATE_LIMIT_ALGORITHM", " sliding-window ") };
        let key = format!("sliding-test-{}", uuid::Uuid::new_v4());
        let first = cache.throttle(&key, 2, 60, true).await.unwrap();
        let second = cache.throttle(&key, 2, 60, true).await.unwrap();
        let third = cache.throttle(&key, 2, 60, true).await.unwrap();
        unsafe { std::env::remove_var("WELLFRIEND_RATE_LIMIT_ALGORITHM") };
        assert!(first.allowed && second.allowed);
        assert!(!third.allowed);
        assert_eq!(third.reason, ThrottleReason::Limited);
        // Two of two used in the current window: the script answers
        // `(W - elapsed) + W - floor(W / 2)` ms, between 30 s and 90 s
        // depending on where in the minute the test runs.
        assert!(
            (30..=90).contains(&third.retry_after),
            "{}",
            third.retry_after
        );
        let mut connection = cache.connection().await.unwrap();
        let stored: Vec<Option<String>> = redis::cmd("HMGET")
            .arg(format!("auth:throttle:sw:{key}"))
            .arg("c")
            .arg("p")
            .query_async(&mut connection)
            .await
            .unwrap();
        assert_eq!(stored[0].as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn unavailable_redis_follows_the_failure_mode() {
        let cache = Cache::disabled();
        let open = cache.throttle("k", 1, 60, false).await.unwrap();
        assert!(open.allowed);
        let closed = cache.throttle("k", 1, 600, true).await.unwrap();
        assert_eq!(
            (closed.allowed, closed.retry_after, closed.reason),
            (false, 60, ThrottleReason::Unavailable)
        );
        assert_eq!(
            cache.throttle("", 1, 60, false).await,
            Err(InvalidThrottlePolicy)
        );
        assert_eq!(
            cache.throttle("k", 1, 0, false).await,
            Err(InvalidThrottlePolicy)
        );
    }

    #[tokio::test]
    async fn an_unreachable_server_is_retried_after_the_backoff() {
        // Port 1 refuses connections; the first attempt fails and is remembered.
        let cache = Cache::connect(Some("redis://127.0.0.1:1")).await;
        assert!(cache.client.is_some());
        assert!(cache.slot.lock().await.last_failure.is_some());
        assert!(cache.exists("k").await.is_none());
        cache.slot.lock().await.last_failure = Some(Instant::now() - RECONNECT_BACKOFF * 2);
        assert!(cache.exists("k").await.is_none());
        assert!(cache.slot.lock().await.last_failure.unwrap().elapsed() < RECONNECT_BACKOFF);
    }
}
