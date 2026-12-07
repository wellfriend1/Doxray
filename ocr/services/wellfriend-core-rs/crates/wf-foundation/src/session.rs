//! Better Auth session credential extraction.
//!
//! The installed Better Auth stores `token.signature` in the session cookie,
//! where the signature is HMAC-SHA256(secret, token) as padded STANDARD
//! base64 (not base64url, not a JWT). A bearer credential must be that same
//! signed form (`requireSignature`, QF-4500); an opaque session token is
//! refused. `cookieCache` is disabled, so the database row is always the
//! authority.
//!
//! Two credentials in one request (two cookies, two Authorization headers, or a
//! cookie plus a bearer token) are refused rather than choosing one identity.

use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use sha2::Sha256;

const MAXIMUM_COOKIE_BYTES: usize = 16 << 10;
const MAXIMUM_CREDENTIAL_BYTES: usize = 2048;

pub const SECURE_COOKIE_NAME: &str = "__Secure-better-auth.session_token";
pub const PLAIN_COOKIE_NAME: &str = "better-auth.session_token";

#[derive(Clone)]
pub struct SessionCredentials {
    cookie_name: &'static str,
    secret: Vec<u8>,
}

impl std::fmt::Debug for SessionCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCredentials")
            .field("cookie_name", &self.cookie_name)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("UNAUTHENTICATED")]
    Unauthenticated,
}

impl SessionCredentials {
    pub fn new(secure_cookie: bool, secret: &[u8]) -> Result<Self, &'static str> {
        if !(32..=4096).contains(&secret.len()) {
            return Err("the session secret must contain between 32 and 4096 bytes");
        }
        Ok(Self {
            cookie_name: if secure_cookie {
                SECURE_COOKIE_NAME
            } else {
                PLAIN_COOKIE_NAME
            },
            secret: secret.to_vec(),
        })
    }

    pub fn cookie_name(&self) -> &'static str {
        self.cookie_name
    }

    /// A 32-byte key for one `purpose`, derived from the session secret
    /// (HMAC-SHA256 over `wellfriend/derived-key/v1/<purpose>`), so another
    /// signed value never shares the session cookie's key and each purpose's
    /// key is independent of the others.
    pub fn derived_key(&self, purpose: &str) -> [u8; 32] {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(b"wellfriend/derived-key/v1/");
        mac.update(purpose.as_bytes());
        mac.finalize().into_bytes().into()
    }

    /// Signs a token the way Better Auth does. Used by tests and fixtures.
    pub fn sign(&self, token: &str) -> String {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(token.as_bytes());
        format!("{token}.{}", STANDARD.encode(mac.finalize().into_bytes()))
    }

    /// Whether `signature` (standard base64 of HMAC-SHA256) signs `value`
    /// with the session secret, checked in constant time by
    /// `Mac::verify_slice` (QF-4476). Use it instead of comparing
    /// [`Self::sign`] output with `==`.
    pub fn verify_signature(&self, value: &str, signature: &str) -> bool {
        let Ok(signature) = STANDARD.decode(signature) else {
            return false;
        };
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(value.as_bytes());
        mac.verify_slice(&signature).is_ok()
    }

    fn signed_token(&self, value: &str) -> Result<String, CredentialError> {
        if value.len() > MAXIMUM_CREDENTIAL_BYTES {
            return Err(CredentialError::Unauthenticated);
        }
        // PathUnescape semantics: strict `%XX` decoding only; `+` stays `+`.
        if !strict_percent_escapes(value) {
            return Err(CredentialError::Unauthenticated);
        }
        let decoded = percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .map_err(|_| CredentialError::Unauthenticated)?;
        let index = decoded.rfind('.').ok_or(CredentialError::Unauthenticated)?;
        if index < 1 || !valid_token(&decoded[..index]) {
            return Err(CredentialError::Unauthenticated);
        }
        let signature_text = &decoded[index + 1..];
        if signature_text.len() != 44 || !signature_text.ends_with('=') {
            return Err(CredentialError::Unauthenticated);
        }
        let signature = STANDARD
            .decode(signature_text)
            .map_err(|_| CredentialError::Unauthenticated)?;
        if signature.len() != 32 {
            return Err(CredentialError::Unauthenticated);
        }
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(decoded[..index].as_bytes());
        mac.verify_slice(&signature)
            .map_err(|_| CredentialError::Unauthenticated)?;
        Ok(decoded[..index].to_owned())
    }

    /// Returns the raw session token named by exactly one credential.
    pub fn token(&self, headers: &HeaderMap) -> Result<String, CredentialError> {
        let mut cookie_value = None;
        let mut cookie_count = 0_usize;
        let mut cookie_bytes = 0_usize;
        for header in headers.get_all(axum::http::header::COOKIE) {
            let header = header
                .to_str()
                .map_err(|_| CredentialError::Unauthenticated)?;
            cookie_bytes += header.len();
            if cookie_bytes > MAXIMUM_COOKIE_BYTES {
                return Err(CredentialError::Unauthenticated);
            }
            for part in header.split(';') {
                if let Some((key, value)) = part.trim().split_once('=')
                    && key == self.cookie_name
                {
                    cookie_count += 1;
                    let mut value = value.trim();
                    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                        value = &value[1..value.len() - 1];
                    }
                    cookie_value = Some(value.to_owned());
                }
            }
        }
        let authorization: Vec<_> = headers
            .get_all(axum::http::header::AUTHORIZATION)
            .iter()
            .collect();
        if cookie_count > 1
            || authorization.len() > 1
            || (cookie_count > 0 && !authorization.is_empty())
        {
            return Err(CredentialError::Unauthenticated);
        }
        if let Some(value) = authorization.first() {
            let value = value
                .to_str()
                .map_err(|_| CredentialError::Unauthenticated)?;
            if value.len() > MAXIMUM_CREDENTIAL_BYTES
                || value.len() < 8
                || !value[..7].eq_ignore_ascii_case("Bearer ")
            {
                return Err(CredentialError::Unauthenticated);
            }
            // QF-4500: only the signed form (`token.signature`, what
            // `set-auth-token` hands out) is a bearer credential. A raw session
            // token is data stored in the session table, not proof of the
            // secret, so it is refused.
            return self.signed_token(value[7..].trim());
        }
        match (cookie_count, cookie_value) {
            (1, Some(value)) => self.signed_token(&value),
            _ => Err(CredentialError::Unauthenticated),
        }
    }
}

fn strict_percent_escapes(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let escaped = bytes.get(index + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit);
            if !escaped {
                return false;
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    true
}

/// The prefix of a session token as it is stored at rest (QF-4860).
pub const STORED_TOKEN_PREFIX: &str = "h1:";

/// The form a session (or tools guest) token is stored in (QF-4860,
/// security assessment 2026-11-10 WF-75): `h1:` and the lower-case hex
/// SHA-256 of the token. Only this form is written to the database and every
/// lookup binds it, so a copy of the table or a backup holds no usable token.
/// A database trigger (`wellfriend_stored_token`) applies the same mapping to
/// any writer that still hands over the raw token and leaves a stored form
/// unchanged; a presented token never has that form ([`valid_token`] refuses
/// `:`).
pub fn stored_token(token: &str) -> String {
    use sha2::Digest as _;
    format!("{STORED_TOKEN_PREFIX}{}", hex::encode(Sha256::digest(token.as_bytes())))
}

pub fn valid_token(value: &str) -> bool {
    (16..=512).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// QF-4476: signed values are verified by the HMAC verifier.
    #[test]
    fn verify_signature_accepts_only_the_exact_signature() {
        let credentials = SessionCredentials::new(true, b"0123456789abcdef0123456789abcdef").unwrap();
        let signed = credentials.sign("token-value");
        let (value, signature) = signed.rsplit_once('.').unwrap();
        assert!(credentials.verify_signature(value, signature));
        assert!(!credentials.verify_signature("token-valuE", signature));
        let mut tampered = signature.to_owned();
        tampered.replace_range(0..1, if tampered.starts_with('A') { "B" } else { "A" });
        assert!(!credentials.verify_signature(value, &tampered));
        assert!(!credentials.verify_signature(value, "not base64!"));
        assert!(!credentials.verify_signature(value, ""));
    }

    /// QF-4860: the stored form is a prefixed SHA-256 and never the token.
    #[test]
    fn stored_token_is_a_prefixed_sha256() {
        let stored = stored_token("abcdefghijklmnopqrstuvwxyz012345");
        assert_eq!(stored.len(), 3 + 64);
        assert!(stored.starts_with(STORED_TOKEN_PREFIX));
        assert!(!stored.contains("abcdefghijklmnop"));
        assert_eq!(stored, stored_token("abcdefghijklmnopqrstuvwxyz012345"));
        assert_ne!(stored, stored_token("abcdefghijklmnopqrstuvwxyz012346"));
        // A stored form can never be presented as a token.
        assert!(!valid_token(&stored));
    }

    fn credentials() -> SessionCredentials {
        SessionCredentials::new(true, &[7_u8; 32]).unwrap()
    }

    #[test]
    fn accepts_a_signed_cookie() {
        let credentials = credentials();
        let token = "abcdefghijklmnopqrstuvwxyz012345";
        let signed = credentials.sign(token);
        let encoded = signed
            .replace('+', "%2B")
            .replace('/', "%2F")
            .replace('=', "%3D");
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_str(&format!("other=1; {}={encoded}", credentials.cookie_name()))
                .unwrap(),
        );
        assert_eq!(credentials.token(&headers).unwrap(), token);
    }

    #[test]
    fn refuses_a_forged_signature() {
        let credentials = credentials();
        let forged = SessionCredentials::new(true, &[8_u8; 32])
            .unwrap()
            .sign("abcdefghijklmnopqrstuvwxyz012345");
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_str(&format!("{}={forged}", credentials.cookie_name())).unwrap(),
        );
        assert!(credentials.token(&headers).is_err());
    }

    #[test]
    fn refuses_two_credentials() {
        let credentials = credentials();
        let signed = credentials.sign("abcdefghijklmnopqrstuvwxyz012345");
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_str(&format!("{}={signed}", credentials.cookie_name())).unwrap(),
        );
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer abcdefghijklmnopqrstuvwxyz012345"),
        );
        assert!(credentials.token(&headers).is_err());
    }

    /// QF-4500 (security assessment 2026-11-10 WF-01): a raw, unsigned
    /// session token after `Bearer` is refused; the signed form is accepted.
    #[test]
    fn refuses_an_opaque_bearer_token_and_accepts_the_signed_one() {
        let credentials = credentials();
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_static("bearer abcdefghijklmnopqrstuvwxyz012345"),
        );
        assert!(credentials.token(&headers).is_err());
        let signed = credentials.sign("abcdefghijklmnopqrstuvwxyz012345");
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {signed}")).unwrap(),
        );
        assert_eq!(
            credentials.token(&headers).unwrap(),
            "abcdefghijklmnopqrstuvwxyz012345"
        );
    }

    #[test]
    fn refuses_the_plain_cookie_when_secure_is_configured() {
        let credentials = credentials();
        let signed = credentials.sign("abcdefghijklmnopqrstuvwxyz012345");
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_str(&format!("{PLAIN_COOKIE_NAME}={signed}")).unwrap(),
        );
        assert!(credentials.token(&headers).is_err());
    }

    #[test]
    fn refuses_malformed_percent_escapes() {
        let credentials = credentials();
        let mut headers = HeaderMap::new();
        headers.insert(
            "cookie",
            HeaderValue::from_str(&format!("{}=abc%zz", credentials.cookie_name())).unwrap(),
        );
        assert!(credentials.token(&headers).is_err());
    }
}
