//! `parseBoundedJsonBody` / `readBoundedJsonBody` (`src/lib/http/*`).

use axum::body::Body;
use axum::http::HeaderMap;
use http_body_util::BodyExt;
use serde_json::Value;

pub const DEFAULT_JSON_BODY_LIMIT: usize = 64 * 1024;

/// The most JSON values one body may hold (WF-14, QF-4557). A large body is
/// mostly string data (images as base64, document text); millions of tiny
/// values (`[0,0,...]`) expand to many times the body size once parsed, so
/// such a body is refused before it is parsed.
pub const MAX_JSON_VALUES: usize = 1_000_000;

/// Counts value separators and container openings outside strings, stopping
/// once `limit` is passed: an upper bound of the values a parse would build.
pub fn json_values_exceed(bytes: &[u8], limit: usize) -> bool {
    if bytes.len() / 2 < limit {
        return false;
    }
    let mut count = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b',' | b'[' | b'{' => {
                count += 1;
                if count > limit {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

#[derive(Debug)]
pub enum BodyError {
    TooLarge,
    Invalid,
}

/// Reads at most `max_bytes`, refusing an oversized declared length before
/// reading, and parses JSON the way `JSON.parse(buffer.toString("utf8"))` does
/// (invalid UTF-8 is replaced, not refused).
pub async fn read_bounded_json(
    headers: &HeaderMap,
    body: Body,
    max_bytes: usize,
) -> Result<Value, BodyError> {
    if let Some(raw) = headers.get(axum::http::header::CONTENT_LENGTH) {
        let length = raw
            .to_str()
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .ok_or(BodyError::TooLarge)?;
        if length > max_bytes as u64 {
            return Err(BodyError::TooLarge);
        }
    }
    let limited = http_body_util::Limited::new(body, max_bytes);
    let bytes = match limited.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error)
            if error
                .downcast_ref::<http_body_util::LengthLimitError>()
                .is_some() =>
        {
            return Err(BodyError::TooLarge);
        }
        Err(_) => return Err(BodyError::Invalid),
    };
    if json_values_exceed(&bytes, MAX_JSON_VALUES) {
        return Err(BodyError::TooLarge);
    }
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(&text).map_err(|_| BodyError::Invalid)
}

#[cfg(test)]
mod value_budget_tests {
    use super::*;

    #[test]
    fn a_body_of_millions_of_tiny_values_is_refused_unparsed() {
        // WF-14 (QF-4557).
        let mut zeros = b"[".to_vec();
        zeros.extend(std::iter::repeat_n(b"0,".as_slice(), MAX_JSON_VALUES + 1).flatten());
        zeros.extend_from_slice(b"0]");
        assert!(json_values_exceed(&zeros, MAX_JSON_VALUES));
        // Commas and brackets inside strings (base64 images, text) are data.
        let mut text = b"{\"image\":\"".to_vec();
        text.extend(std::iter::repeat_n(b',', 4 * MAX_JSON_VALUES));
        text.extend_from_slice(b"\\\",[{\"}");
        assert!(!json_values_exceed(&text, MAX_JSON_VALUES));
        assert!(!json_values_exceed(b"[1,2,3]", MAX_JSON_VALUES));
    }
}
