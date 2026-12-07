//! `src/backend/contracts/canonical-evidence.ts`: `canonicalJson`,
//! `sha256Hex` and `documentAuditHash`.
//!
//! RC2-11: this is the only copy; domain crates call it.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::js;

/// `normalizeCanonicalValue`: object keys sorted with `localeCompare`, then
/// re-enumerated in JavaScript property order by `Object.fromEntries`; `-0`
/// becomes `0`. The result is also what `JSON.parse(canonicalJson(value))`
/// yields (the repository `json(value)` helper).
pub fn canonical_value(value: &Value) -> Value {
    match value {
        Value::Number(number) => js::normalize(Value::Number(number.clone())),
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            // `Array.prototype.sort` is stable; equal keys keep their order.
            entries.sort_by(|(left, _), (right, _)| js::locale_compare(left, right));
            let out: Map<String, Value> = entries
                .into_iter()
                .map(|(key, entry)| (key.clone(), canonical_value(entry)))
                .collect();
            Value::Object(js::js_ordered(out))
        }
        other => other.clone(),
    }
}

/// `canonicalJson(value)`.
pub fn canonical_json(value: &Value) -> String {
    js::stringify(&canonical_value(value))
}

/// `sha256Hex(value)`.
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    crate::relation::hex(&Sha256::digest(bytes.as_ref()))
}

/// `/^[0-9a-f]{64}$/`.
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The message `documentAuditHash` throws for a malformed previous hash.
pub const MALFORMED_PREVIOUS_HASH: &str = "Previous audit hash is malformed.";

/// `documentAuditHash(canonicalPayload, previousHash)`; `Err` carries the
/// message TypeScript throws.
pub fn document_audit_hash(
    payload: &Value,
    previous_hash: Option<&str>,
) -> Result<String, &'static str> {
    if let Some(previous) = previous_hash
        && !is_sha256_hex(previous)
    {
        return Err(MALFORMED_PREVIOUS_HASH);
    }
    Ok(sha256_hex(format!(
        "{}{}",
        canonical_json(payload),
        previous_hash.unwrap_or("")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_sort_with_locale_compare_and_index_keys_first() {
        let value = json!({"b": 1, "B": 2, "a": {"z": 0.0, "_y": -0.0}, "10": 3, "2": 4});
        assert_eq!(
            canonical_json(&value),
            r#"{"2":4,"10":3,"a":{"_y":0,"z":0},"b":1,"B":2}"#
        );
        let value = json!({"b": 1, "B": 2, "a_b": 3, "ab": 4, "a1": 5, "A": 6});
        assert_eq!(
            canonical_json(&value),
            r#"{"A":6,"a_b":3,"a1":5,"ab":4,"b":1,"B":2}"#
        );
    }

    #[test]
    fn audit_hash_chains() {
        let payload = json!({"a": 1});
        let first = document_audit_hash(&payload, None).unwrap();
        assert_eq!(first, sha256_hex("{\"a\":1}"));
        assert_eq!(
            document_audit_hash(&payload, Some("bad")),
            Err(MALFORMED_PREVIOUS_HASH)
        );
        assert_eq!(
            document_audit_hash(&payload, Some(&first)).unwrap(),
            sha256_hex(format!("{{\"a\":1}}{first}"))
        );
    }
}
