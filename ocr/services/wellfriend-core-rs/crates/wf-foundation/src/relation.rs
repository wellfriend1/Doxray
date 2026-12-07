//! `boundedPolicyRelation(s)` from `src/backend/contracts/policy-relations.ts`.
//! Lengths are measured in UTF-16 code units, as JavaScript `String.length` is.

use sha2::{Digest, Sha256};

pub const MAX_POLICY_RELATION_LENGTH: usize = 256;

pub fn bounded_relation(prefix: &str, value: &str) -> String {
    let relation = format!("{prefix}:{value}");
    if relation.encode_utf16().count() <= MAX_POLICY_RELATION_LENGTH {
        return relation;
    }
    // `prefix.replace(/[^A-Za-z0-9_.-]/g, "_").slice(0, 64)`: every UTF-16 unit
    // that is not in the safe set (including each surrogate) becomes `_`.
    let safe: String = prefix
        .encode_utf16()
        .map(|unit| match char::from_u32(u32::from(unit)) {
            Some(c) if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') => c,
            _ => '_',
        })
        .take(64)
        .collect();
    let safe = if safe.is_empty() {
        "relation".to_owned()
    } else {
        safe
    };
    let digest = Sha256::digest(relation.as_bytes());
    format!("{safe}:sha256:{}", hex(&digest))
}

pub fn bounded_relations(prefix: &str, values: &[String], empty_value: &str) -> Vec<String> {
    if values.is_empty() {
        return vec![bounded_relation(prefix, empty_value)];
    }
    values
        .iter()
        .map(|value| bounded_relation(prefix, value))
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_relations_are_verbatim() {
        assert_eq!(bounded_relation("session", "active"), "session:active");
    }

    #[test]
    fn long_relations_are_hashed_with_a_sanitised_prefix() {
        let long = "x".repeat(300);
        let result = bounded_relation("scoped role", &long);
        assert!(result.starts_with("scoped_role:sha256:"));
        assert_eq!(result.len(), "scoped_role:sha256:".len() + 64);
    }

    #[test]
    fn utf16_length_is_used() {
        // 128 astral characters are 256 UTF-16 units; with the prefix it exceeds the bound.
        let astral = "😀".repeat(128);
        assert!(bounded_relation("p", &astral).starts_with("p:sha256:"));
    }

    #[test]
    fn empty_lists_use_the_fallback() {
        assert_eq!(
            bounded_relations("permission", &[], "none"),
            vec!["permission:none".to_owned()]
        );
    }
}
