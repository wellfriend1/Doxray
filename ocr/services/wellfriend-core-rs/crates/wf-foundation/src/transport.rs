//! Signed transport facts from the Next.js forwarder.
//!
//! The Rust service listens on loopback only, but the facts that the browser
//! edge established (the public origin, the trusted client IP written by
//! Nginx as `x-real-ip`, and the original method and path) are still signed by
//! the forwarder and bound to this exact request, so a local process cannot
//! forge an IP or an origin, and a signature cannot be replayed on another path.
//!
//! Header: `X-Wellfriend-Core-Transport: v1.<unix-ms>.<base64url(json)>.<base64url(hmac)>`
//! where the HMAC-SHA256 key is `WELLFRIEND_CORE_RS_INTERNAL_SECRET` and the
//! signed message is `v1.<unix-ms>.<base64url(json)>`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

pub const TRANSPORT_HEADER: &str = "X-Wellfriend-Core-Transport";
const MAX_HEADER_BYTES: usize = 4096;
const MAX_SKEW_MS: i64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransportFacts {
    /// `requestPublicOrigin(request)` computed by Next.js, or null.
    pub public_origin: Option<String>,
    /// `trustedClientIpFromHeaders(headers)`, or null.
    pub client_ip: Option<String>,
    /// The original request method (upper case).
    pub method: String,
    /// The original path and query, e.g. `/api/document-platform/links?limit=5`.
    pub path: String,
    /// Whether the Next.js process runs as production (`isProductionRuntime`).
    pub production: bool,
}

#[derive(Clone)]
pub struct TransportKey(Vec<u8>);

impl std::fmt::Debug for TransportKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TransportKey(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("missing transport facts")]
    Missing,
    #[error("invalid transport facts")]
    Invalid,
    #[error("stale transport facts")]
    Stale,
    #[error("transport facts do not bind this request")]
    Mismatch,
}

impl TransportKey {
    pub fn new(secret: &[u8]) -> Result<Self, &'static str> {
        if !(32..=4096).contains(&secret.len()) {
            return Err("WELLFRIEND_CORE_RS_INTERNAL_SECRET must contain 32-4096 bytes");
        }
        Ok(Self(secret.to_vec()))
    }

    fn mac(&self, message: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC accepts any key length");
        mac.update(message.as_bytes());
        mac
    }

    /// Produces a header value; used by tests and the Rust fixture client.
    pub fn sign(&self, facts: &TransportFacts, at_ms: i64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(facts).expect("facts serialise"));
        let message = format!("v1.{at_ms}.{payload}");
        let signature = URL_SAFE_NO_PAD.encode(self.mac(&message).finalize().into_bytes());
        format!("{message}.{signature}")
    }

    pub fn verify(
        &self,
        header: Option<&str>,
        method: &str,
        path_and_query: &str,
        now_ms: i64,
    ) -> Result<TransportFacts, TransportError> {
        let header = header.ok_or(TransportError::Missing)?;
        if header.len() > MAX_HEADER_BYTES {
            return Err(TransportError::Invalid);
        }
        let mut parts = header.split('.');
        let (Some("v1"), Some(at), Some(payload), Some(signature), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(TransportError::Invalid);
        };
        let at_ms: i64 = at.parse().map_err(|_| TransportError::Invalid)?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| TransportError::Invalid)?;
        self.mac(&format!("v1.{at}.{payload}"))
            .verify_slice(&signature)
            .map_err(|_| TransportError::Invalid)?;
        if (now_ms - at_ms).abs() > MAX_SKEW_MS {
            return Err(TransportError::Stale);
        }
        let facts: TransportFacts = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(payload)
                .map_err(|_| TransportError::Invalid)?,
        )
        .map_err(|_| TransportError::Invalid)?;
        if !facts.method.eq_ignore_ascii_case(method) || facts.path != path_and_query {
            return Err(TransportError::Mismatch);
        }
        Ok(facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> TransportFacts {
        TransportFacts {
            public_origin: Some("https://documents.wellfriend.dev".into()),
            client_ip: Some("203.0.113.7".into()),
            method: "POST".into(),
            path: "/api/document-platform/links".into(),
            production: true,
        }
    }

    #[test]
    fn round_trip() {
        let key = TransportKey::new(&[1; 32]).unwrap();
        let header = key.sign(&facts(), 1_000);
        assert_eq!(
            key.verify(Some(&header), "POST", "/api/document-platform/links", 1_500)
                .unwrap(),
            facts()
        );
    }

    #[test]
    fn refuses_replay_on_another_path_or_method() {
        let key = TransportKey::new(&[1; 32]).unwrap();
        let header = key.sign(&facts(), 1_000);
        assert_eq!(
            key.verify(
                Some(&header),
                "POST",
                "/api/document-platform/links/x",
                1_000
            ),
            Err(TransportError::Mismatch)
        );
        assert_eq!(
            key.verify(Some(&header), "GET", "/api/document-platform/links", 1_000),
            Err(TransportError::Mismatch)
        );
    }

    #[test]
    fn refuses_stale_and_forged() {
        let key = TransportKey::new(&[1; 32]).unwrap();
        let header = key.sign(&facts(), 1_000);
        assert_eq!(
            key.verify(
                Some(&header),
                "POST",
                "/api/document-platform/links",
                40_000
            ),
            Err(TransportError::Stale)
        );
        let other = TransportKey::new(&[2; 32]).unwrap();
        assert_eq!(
            other.verify(Some(&header), "POST", "/api/document-platform/links", 1_000),
            Err(TransportError::Invalid)
        );
        assert_eq!(
            key.verify(None, "POST", "/", 0),
            Err(TransportError::Missing)
        );
    }

    #[test]
    fn verifies_a_typescript_signed_vector() {
        // Produced by `signRustCoreTransport` in src/backend/integrations/core-rs/forward.ts.
        let header = "v1.1700000000000.eyJwdWJsaWNPcmlnaW4iOiJodHRwczovL2RvY3VtZW50cy53ZWxsZnJpZW5kLmRldiIsImNsaWVudElwIjoiMjAzLjAuMTEzLjciLCJtZXRob2QiOiJQT1NUIiwicGF0aCI6Ii9hcGkvZG9jdW1lbnQtcGxhdGZvcm0vbGlua3M_eD0xIiwicHJvZHVjdGlvbiI6dHJ1ZX0.cHuQ0ZpimELC51DJIJplB5Kunn-XI6i-KUjy2IRfOXU";
        let key = TransportKey::new(b"0123456789abcdef0123456789abcdef").unwrap();
        let facts = key
            .verify(
                Some(header),
                "POST",
                "/api/document-platform/links?x=1",
                1_700_000_000_000,
            )
            .unwrap();
        assert_eq!(facts.client_ip.as_deref(), Some("203.0.113.7"));
        assert!(facts.production);
    }
}
