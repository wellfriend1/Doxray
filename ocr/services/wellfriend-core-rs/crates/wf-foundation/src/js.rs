//! JavaScript value semantics the TypeScript implementation relies on:
//! `Number#toString` and `JSON.stringify` (number formatting, string escaping,
//! property order), `JSON.parse` (array-index keys first, every number a
//! double), `String#length`/`slice`/`trim` in UTF-16 units,
//! `String#localeCompare` (ICU root collation), `Number(string)`,
//! `encodeURIComponent`/`decodeURIComponent`, `URLSearchParams` and the
//! `new Date(isoString)` parse used after zod datetime validation.
//!
//! RC2-11: this is the only copy; domain crates re-export it.

use std::cmp::Ordering;
use std::sync::OnceLock;

use chrono::{NaiveDate, NaiveDateTime, TimeZone};
use serde_json::{Map, Number, Value};

/// `Number.MAX_SAFE_INTEGER`.
pub const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `Number.prototype.toString()` (also `String(number)`).
pub fn number_to_string(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let mut buffer = ryu_js::Buffer::new();
    buffer.format(value).to_owned()
}

/// `JSON.stringify(number)`: `null` for `NaN` and the infinities.
pub fn json_number(value: f64) -> String {
    if value.is_finite() {
        number_to_string(value)
    } else {
        "null".to_owned()
    }
}

/// A JavaScript number as the JSON value Rust keeps: integral values within
/// the safe range become integers, so `1.0` and `-0` render as `1` and `0`.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        return Value::Number((value as i64).into());
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn number_text(number: &Number) -> String {
    if let Some(value) = number.as_i64() {
        if value.unsigned_abs() <= MAX_SAFE_INTEGER as u64 {
            return value.to_string();
        }
        return number_to_string(value as f64);
    }
    if let Some(value) = number.as_u64() {
        if value <= MAX_SAFE_INTEGER as u64 {
            return value.to_string();
        }
        return number_to_string(value as f64);
    }
    json_number(number.as_f64().unwrap_or(0.0))
}

fn write_string(out: &mut String, value: &str) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in key_order(map).into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify(value)` (no indentation). Object keys are written in
/// JavaScript property order whatever order the map holds them in.
pub fn stringify(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// Whether `key` is a JavaScript array index (`"0"`, `"17"`, below 2^32 - 1).
pub fn is_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key != "0" && key.starts_with('0') {
        return None;
    }
    let parsed: u64 = key.parse().ok()?;
    (parsed < u64::from(u32::MAX)).then_some(parsed as u32)
}

/// A JavaScript object's own-property order: array-index keys ascending,
/// then the other keys in insertion order.
pub fn key_order(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    if !map.keys().any(|key| is_array_index(key).is_some()) {
        return map.iter().collect();
    }
    let mut indexed: Vec<(u32, &String, &Value)> = map
        .iter()
        .filter_map(|(key, value)| is_array_index(key).map(|index| (index, key, value)))
        .collect();
    indexed.sort_by_key(|(index, _, _)| *index);
    let mut out: Vec<(&String, &Value)> = indexed
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .collect();
    out.extend(map.iter().filter(|(key, _)| is_array_index(key).is_none()));
    out
}

/// Reorders an object's keys into JavaScript property order.
pub fn js_ordered(map: Map<String, Value>) -> Map<String, Value> {
    if !map.keys().any(|key| is_array_index(key).is_some()) {
        return map;
    }
    let mut indexed: Vec<(u32, String, Value)> = Vec::new();
    let mut named: Vec<(String, Value)> = Vec::new();
    for (key, value) in map {
        match is_array_index(&key) {
            Some(index) => indexed.push((index, key, value)),
            None => named.push((key, value)),
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    indexed
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .chain(named)
        .collect()
}

/// Gives a parsed JSON value the shape JavaScript holds after `JSON.parse`
/// (or a Prisma JSON read): every number a double, kept as an integer when it
/// is an integral value within the safe range (`1.0` becomes `1`), and object
/// keys in JavaScript property order.
pub fn normalize(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_i64() {
            Some(value) if value.unsigned_abs() <= MAX_SAFE_INTEGER as u64 => Value::Number(number),
            _ => self::number(number.as_f64().unwrap_or(0.0)),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        Value::Object(map) => Value::Object(js_ordered(
            map.into_iter()
                .map(|(key, item)| (key, normalize(item)))
                .collect(),
        )),
        other => other,
    }
}

/// `left.localeCompare(right)`: the default ICU collation (root/en,
/// tertiary strength), as V8 evaluates it.
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    static COLLATOR: OnceLock<icu_collator::CollatorBorrowed<'static>> = OnceLock::new();
    let collator = COLLATOR.get_or_init(|| {
        icu_collator::Collator::try_new(Default::default(), Default::default())
            .expect("the compiled root collation is available")
    });
    collator.compare(left, right)
}

/// JavaScript `<` on strings: UTF-16 code unit order.
pub fn utf16_cmp(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// `String.prototype.length`.
pub fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `value.slice(0, n)` measured in UTF-16 units (a split surrogate pair is
/// dropped, which is the only difference to JavaScript, whose result would
/// end in a lone surrogate that cannot be represented in Rust).
pub fn utf16_prefix(value: &str, units: usize) -> &str {
    let mut count = 0;
    for (index, c) in value.char_indices() {
        let width = c.len_utf16();
        if count + width > units {
            return &value[..index];
        }
        count += width;
    }
    value
}

/// [`utf16_prefix`] as an owned string.
pub fn utf16_slice(value: &str, units: usize) -> String {
    utf16_prefix(value, units).to_owned()
}

/// `value.slice(-n)` measured in UTF-16 code units.
pub fn utf16_tail(value: &str, count: usize) -> String {
    let total = utf16_len(value);
    if count >= total {
        return value.to_owned();
    }
    let skip = total - count;
    let mut units = 0;
    let mut out = String::new();
    for c in value.chars() {
        if units >= skip {
            out.push(c);
        }
        units += c.len_utf16();
    }
    out
}

/// ECMAScript `WhiteSpace` and `LineTerminator`.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{09}'
            | '\u{0A}'
            | '\u{0B}'
            | '\u{0C}'
            | '\u{0D}'
            | '\u{20}'
            | '\u{A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim()`.
pub fn trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

/// `Number(text)` (ECMAScript `StringToNumber`).
pub fn string_to_number(text: &str) -> f64 {
    let trimmed = trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            // Exact (correctly rounded) below 2^128; beyond, accumulate.
            return u128::from_str_radix(digits, radix).map_or_else(
                |_| {
                    digits.chars().fold(0.0, |acc, c| {
                        acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
                    })
                },
                |value| value as f64,
            );
        }
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let valid = {
        let body = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
        let (mantissa, exponent) = match body.find(['e', 'E']) {
            Some(at) => (&body[..at], Some(&body[at + 1..])),
            None => (body, None),
        };
        let mantissa_ok = {
            let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
            (!whole.is_empty() || !fraction.is_empty())
                && whole.bytes().all(|b| b.is_ascii_digit())
                && fraction.bytes().all(|b| b.is_ascii_digit())
        };
        let exponent_ok = exponent.is_none_or(|e| {
            let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        });
        mantissa_ok && exponent_ok
    };
    if !valid {
        return f64::NAN;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// JavaScript `String(value)` for a JSON value: arrays join their elements
/// with `,` (a `null` element is empty), objects are `[object Object]`.
pub fn to_js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(_) => number_to_string(value.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => to_js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JavaScript truthiness of a parsed JSON value (`undefined` is `None`).
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `Number.isSafeInteger(value)`.
pub fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER
}

const URI_COMPONENT_SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// `encodeURIComponent`.
pub fn encode_uri_component(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, URI_COMPONENT_SAFE).to_string()
}

/// `decodeURIComponent`; `None` exactly where JavaScript throws `URIError`
/// (an escape that is not `%` and two hex digits, or bytes that are not
/// UTF-8).
pub fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            // Exactly two hex digits: `u8::from_str_radix` alone would also
            // take a leading sign ("%+1"), which `decodeURIComponent` rejects.
            let hex = bytes.get(index + 1..index + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `new URLSearchParams(search)` entries of a request path and query.
pub fn search_params(path_and_query: &str) -> Vec<(String, String)> {
    let Some((_, query)) = path_and_query.split_once('?') else {
        return Vec::new();
    };
    let query = query.split('#').next().unwrap_or("");
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// `url.searchParams.get(name)`.
pub fn search_param(path_and_query: &str, name: &str) -> Option<String> {
    search_params(path_and_query)
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

/// `url.searchParams.has(name)`.
pub fn has_search_param(path_and_query: &str, name: &str) -> bool {
    search_params(path_and_query)
        .iter()
        .any(|(key, _)| key == name)
}

/// `new Date(text)` for the ISO forms zod's `datetime({ offset: true })`
/// admits, plain dates (UTC midnight) and offset-less date-times (local time
/// in V8; the servers run in UTC), at millisecond precision (extra fraction
/// digits truncate, as V8 does). `None` where JavaScript yields an Invalid
/// Date for these forms; other legacy formats are treated as invalid.
pub fn parse_iso_datetime(text: &str) -> Option<NaiveDateTime> {
    if text.len() == 10 {
        return NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .and_then(|date| date.and_hms_opt(0, 0, 0));
    }
    let (date, rest) = text.split_once('T')?;
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let (time, offset_minutes) =
        if let Some(time) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            (time, 0_i64)
        } else if let Some(at) = rest.rfind(['+', '-']) {
            let (time, offset) = rest.split_at(at);
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = offset[1..].split_once(':')?;
            (
                time,
                sign * (hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?),
            )
        } else {
            (rest, 0)
        };
    let mut parts = time.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next()?.parse().ok()?;
    let (second, millis) = match parts.next() {
        None => (0, 0),
        Some(seconds) => {
            let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
            let digits: String = fraction
                .chars()
                .chain(std::iter::repeat('0'))
                .take(3)
                .collect();
            (whole.parse::<u32>().ok()?, digits.parse::<u32>().ok()?)
        }
    };
    if parts.next().is_some() {
        return None;
    }
    let local = date.and_hms_milli_opt(hour, minute, second, millis)?;
    Some(local - chrono::Duration::minutes(offset_minutes))
}

/// `Date.parse(text)` for the forms of [`parse_iso_datetime`], in
/// milliseconds since the epoch.
pub fn parse_iso_millis(text: &str) -> Option<i64> {
    parse_iso_datetime(text).map(epoch_ms)
}

/// Milliseconds since the epoch of a naive UTC timestamp.
pub fn epoch_ms(value: NaiveDateTime) -> i64 {
    chrono::Utc.from_utc_datetime(&value).timestamp_millis()
}

/// `Date.prototype.toISOString` for a UTC timestamp in milliseconds.
pub fn iso_from_millis(ms: i64) -> String {
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .naive_utc();
    crate::time::iso(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_print_like_javascript() {
        for (value, text) in [
            (1.0, "1"),
            (72.0, "72"),
            (0.1, "0.1"),
            (1.5, "1.5"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (123456789012345680000.0, "123456789012345680000"),
            (0.000001, "0.000001"),
            (-2.5e-8, "-2.5e-8"),
            (1.2345e25, "1.2345e+25"),
            (-0.0, "0"),
            (9_007_199_254_740_993.0, "9007199254740992"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(number_to_string(value), text);
        }
        assert_eq!(json_number(f64::NAN), "null");
        assert_eq!(stringify(&json!(-0.0)), "0");
        assert_eq!(stringify(&json!(1e21)), "1e+21");
    }

    #[test]
    fn strings_escape_like_javascript() {
        assert_eq!(
            stringify(&json!("a\"b\\\n\u{1f}\u{2028}")),
            "\"a\\\"b\\\\\\n\\u001f\u{2028}\""
        );
    }

    #[test]
    fn parse_order_and_numbers_match_json_parse() {
        let value: Value =
            serde_json::from_str(r#"{"b":1.0,"10":2,"a":-0.0,"2":[3.50],"01":4}"#).unwrap();
        let normalized = normalize(value);
        assert_eq!(
            stringify(&normalized),
            r#"{"2":[3.5],"10":2,"b":1,"a":0,"01":4}"#
        );
        assert_eq!(normalized["b"].as_i64(), Some(1));
        let big: Value = serde_json::from_str("[9007199254740993]").unwrap();
        assert!(normalize(big)[0].is_f64());
        // Stringify orders keys even when the map was built out of order.
        let mut map = Map::new();
        map.insert("b".into(), json!(1));
        map.insert("3".into(), json!(2));
        assert_eq!(stringify(&Value::Object(map)), r#"{"3":2,"b":1}"#);
    }

    #[test]
    fn trim_and_lengths() {
        assert_eq!(trim("\u{FEFF} a \u{3000}"), "a");
        assert_eq!(trim("\u{85}a"), "\u{85}a");
        assert_eq!(utf16_len("😀a"), 3);
        assert_eq!(utf16_prefix("ab😀c", 3), "ab");
        assert_eq!(utf16_slice("ab😀c", 4), "ab😀");
        assert_eq!(utf16_tail("ab😀c", 3), "😀c");
    }

    #[test]
    fn string_to_number_matches_javascript() {
        assert_eq!(string_to_number(" 5 "), 5.0);
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("0x10"), 16.0);
        assert_eq!(string_to_number("0X1f"), 31.0);
        assert_eq!(string_to_number("1e1"), 10.0);
        assert_eq!(string_to_number(".5"), 0.5);
        assert_eq!(string_to_number("5."), 5.0);
        assert!(string_to_number("5px").is_nan());
        assert!(string_to_number(".").is_nan());
        assert!(string_to_number("1.2.3").is_nan());
        assert!(string_to_number("0x").is_nan());
        assert!(string_to_number("-0x10").is_nan());
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn uri_components_match_javascript() {
        assert_eq!(encode_uri_component("a b/é*'()"), "a%20b%2F%C3%A9*'()");
        assert_eq!(
            decode_uri_component("a%20b%2F%C3%A9").as_deref(),
            Some("a b/é")
        );
        assert_eq!(decode_uri_component("é+").as_deref(), Some("é+"));
        assert!(decode_uri_component("%E0%A4%A").is_none());
        assert!(decode_uri_component("%").is_none());
        assert!(decode_uri_component("%+1").is_none());
        assert!(decode_uri_component("%C3a").is_none());
        assert!(decode_uri_component("%ED%A0%80").is_none());
    }

    #[test]
    fn search_params_decode() {
        let url = "/x?a=1+2&a=3&b=%zz&c=a+b%20c&flag";
        assert_eq!(search_param(url, "a").as_deref(), Some("1 2"));
        assert_eq!(search_param(url, "b").as_deref(), Some("%zz"));
        assert_eq!(search_param(url, "c").as_deref(), Some("a b c"));
        assert!(has_search_param(url, "flag"));
        assert_eq!(search_param("/x", "a"), None);
    }

    #[test]
    fn iso_parsing_matches_date_parse() {
        assert_eq!(
            parse_iso_millis("2020-01-01T00:00:00.123456Z"),
            Some(1_577_836_800_123)
        );
        assert_eq!(
            parse_iso_millis("2020-01-01T05:30:00+05:30"),
            Some(1_577_836_800_000)
        );
        assert_eq!(
            parse_iso_millis("2020-01-01T00:00Z"),
            Some(1_577_836_800_000)
        );
        assert_eq!(
            parse_iso_millis("2019-12-31T23:00:00.5-01:00"),
            Some(1_577_836_800_500)
        );
        assert_eq!(parse_iso_millis("2020-01-01"), Some(1_577_836_800_000));
        assert_eq!(parse_iso_millis("2020-13-01T00:00Z"), None);
        assert_eq!(
            parse_iso_datetime("2026-01-01T10:00+05:30")
                .unwrap()
                .to_string(),
            "2026-01-01 04:30:00"
        );
        assert_eq!(
            iso_from_millis(1_577_836_800_123),
            "2020-01-01T00:00:00.123Z"
        );
    }

    #[test]
    fn locale_compare_matches_icu_root() {
        let mut keys = vec![
            "b",
            "B",
            "a",
            "_x",
            "A",
            "10",
            "2",
            "contentSha256",
            "content",
        ];
        keys.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            keys,
            [
                "_x",
                "10",
                "2",
                "a",
                "A",
                "b",
                "B",
                "content",
                "contentSha256"
            ]
        );
        let mut more = vec!["e", "é", "f", "-a", "a-b", "a_b", "ab", "_x"];
        more.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(more, ["_x", "-a", "a_b", "a-b", "ab", "e", "é", "f"]);
    }
}
