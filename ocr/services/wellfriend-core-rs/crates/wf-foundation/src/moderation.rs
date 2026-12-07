//! `src/lib/user-moderation.ts`: the IP and device bans a request is checked
//! against (`getModerationBlockForRequest`,
//! `getModerationBlockForCurrentRequest`).

use axum::http::HeaderMap;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::js;

/// The block TypeScript returns (`"ip-banned"` before `"device-banned"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModerationBlock {
    IpBanned,
    DeviceBanned,
}

impl ModerationBlock {
    pub fn as_str(self) -> &'static str {
        match self {
            ModerationBlock::IpBanned => "ip-banned",
            ModerationBlock::DeviceBanned => "device-banned",
        }
    }
}

/// `request.headers.get("user-agent")`: a header value is a ByteString, so
/// every byte is one character (latin1), as Node decodes it.
pub fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers.get(axum::http::header::USER_AGENT).map(|value| {
        value
            .as_bytes()
            .iter()
            .map(|&byte| char::from(byte))
            .collect()
    })
}

/// `deviceFingerprintForUserAgent(userAgent)`: the trimmed agent, cut to 1000
/// UTF-16 units, hashed; `None` when that is empty.
pub fn device_fingerprint(user_agent: Option<&str>) -> Option<String> {
    let normalized = js::utf16_prefix(js::trim(user_agent.unwrap_or("")), 1000);
    if normalized.is_empty() {
        return None;
    }
    Some(crate::relation::hex(&Sha256::digest(
        format!("wellfriend-device-ban:{normalized}").as_bytes(),
    )))
}

/// The two ban lookups. `ip` is what the caller's TypeScript passes:
/// `clientIpFromRequest` (`"unknown"` when there is no trusted address) for
/// `getModerationBlockForRequest`, `trustedClientIpFromHeaders` (`None`
/// skips the lookup) for `getModerationBlockForCurrentRequest`. Both lookups
/// run before either decides, as `Promise.all` does, so a failing lookup
/// fails the check even when the other found a ban.
pub async fn block(
    pool: &PgPool,
    user_id: &str,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> Result<Option<ModerationBlock>, sqlx::Error> {
    let ip_ban = async {
        match ip {
            Some(ip) => sqlx::query_scalar::<_, bool>(
                r#"SELECT EXISTS (SELECT 1 FROM "UserIpBan" WHERE "userId" = $1 AND "ipAddress" = $2 AND active = true AND "revokedAt" IS NULL)"#,
            )
            .bind(user_id)
            .bind(ip)
            .fetch_one(pool)
            .await,
            None => Ok(false),
        }
    };
    let device_ban = async {
        match device_fingerprint(user_agent) {
            Some(fingerprint) => sqlx::query_scalar::<_, bool>(
                r#"SELECT EXISTS (SELECT 1 FROM "UserDeviceBan" WHERE "userId" = $1 AND "deviceFingerprint" = $2 AND active = true AND "revokedAt" IS NULL)"#,
            )
            .bind(user_id)
            .bind(fingerprint)
            .fetch_one(pool)
            .await,
            None => Ok(false),
        }
    };
    let (ip_ban, device_ban) = tokio::try_join!(ip_ban, device_ban)?;
    Ok(if ip_ban {
        Some(ModerationBlock::IpBanned)
    } else if device_ban {
        Some(ModerationBlock::DeviceBanned)
    } else {
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_follow_the_typescript_normalisation() {
        assert_eq!(device_fingerprint(Some(" \u{feff} ")), None);
        assert_eq!(device_fingerprint(None), None);
        assert_eq!(
            device_fingerprint(Some("  Agent/1.0\u{3000}")),
            device_fingerprint(Some("Agent/1.0"))
        );
        let long = "a".repeat(1200);
        assert_eq!(
            device_fingerprint(Some(&long)),
            device_fingerprint(Some(&"a".repeat(1000)))
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::USER_AGENT,
            axum::http::HeaderValue::from_bytes(b"caf\xe9").unwrap(),
        );
        assert_eq!(user_agent(&headers).as_deref(), Some("caf\u{e9}"));
    }
}
