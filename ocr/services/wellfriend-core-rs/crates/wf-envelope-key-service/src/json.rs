//! The JSON the key service reads and the canonical bytes it hashes.
//!
//! Persisted key references bind the SHA-256 of the context exactly as the
//! original Node service serialised it: `JSON.stringify` of the context after
//! sorting every object's keys. That fixes three things a general-purpose JSON
//! library would change:
//!
//! - strings are sequences of UTF-16 code units, so an escaped lone surrogate
//!   (`"\ud800"`, legal JSON) survives and is re-escaped as `\ud800`;
//! - property order is ECMAScript's: integer-like keys ("array indices")
//!   ascending by value first, then the other keys in code-unit order;
//! - numbers are JavaScript doubles printed by `Number.prototype.toString`
//!   (`1e21` -> `1e+21`, `1e-7` -> `1e-7`, `-0` -> `0`), and a literal that
//!   overflows to infinity serialises as `null`.

use std::collections::HashMap;

/// Nesting limit of requests and contexts (a deeper request is invalid).
pub const MAX_DEPTH: usize = 64;

/// Invalid JSON, or a value that is not a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    /// The literal as written; interpreted as an IEEE double when used.
    Number(String),
    /// UTF-16 code units, lone surrogates included.
    String(Vec<u16>),
    Array(Vec<Value>),
    /// Properties in first-insertion order; a repeated key keeps its first
    /// position and takes the last value, as `JSON.parse` does.
    Object(Vec<(Vec<u16>, Value)>),
}

impl Value {
    /// The property `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        let Value::Object(entries) = self else {
            return None;
        };
        let wanted: Vec<u16> = key.encode_utf16().collect();
        entries
            .iter()
            .find(|(name, _)| *name == wanted)
            .map(|(_, value)| value)
    }

    /// The value of a string that is also valid Unicode.
    pub fn as_text(&self) -> Option<String> {
        match self {
            Value::String(units) => String::from_utf16(units).ok(),
            _ => None,
        }
    }

    pub fn as_units(&self) -> Option<&[u16]> {
        match self {
            Value::String(units) => Some(units),
            _ => None,
        }
    }
}

/// Parses exactly one JSON value surrounded by optional whitespace.
pub fn parse(text: &str) -> Result<Value, Invalid> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        index: 0,
    };
    let value = parser.value(0)?;
    parser.space();
    if parser.index != parser.bytes.len() {
        return Err(Invalid);
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    text: &'a str,
    index: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.bytes.get(self.index) {
            self.index += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), Invalid> {
        if self.peek() == Some(byte) {
            self.index += 1;
            Ok(())
        } else {
            Err(Invalid)
        }
    }

    fn literal(&mut self, word: &[u8]) -> Result<(), Invalid> {
        if self.bytes[self.index..].starts_with(word) {
            self.index += word.len();
            Ok(())
        } else {
            Err(Invalid)
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, Invalid> {
        if depth > MAX_DEPTH {
            return Err(Invalid);
        }
        self.space();
        match self.peek().ok_or(Invalid)? {
            b'"' => Ok(Value::String(self.string()?)),
            b'{' => {
                self.index += 1;
                let mut entries: Vec<(Vec<u16>, Value)> = Vec::new();
                let mut positions: HashMap<Vec<u16>, usize> = HashMap::new();
                self.space();
                if self.peek() == Some(b'}') {
                    self.index += 1;
                    return Ok(Value::Object(entries));
                }
                loop {
                    self.space();
                    if self.peek() != Some(b'"') {
                        return Err(Invalid);
                    }
                    let key = self.string()?;
                    self.space();
                    self.expect(b':')?;
                    let item = self.value(depth + 1)?;
                    match positions.get(&key) {
                        Some(&position) => entries[position].1 = item,
                        None => {
                            positions.insert(key.clone(), entries.len());
                            entries.push((key, item));
                        }
                    }
                    self.space();
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b'}') => {
                            self.index += 1;
                            return Ok(Value::Object(entries));
                        }
                        _ => return Err(Invalid),
                    }
                }
            }
            b'[' => {
                self.index += 1;
                let mut items = Vec::new();
                self.space();
                if self.peek() == Some(b']') {
                    self.index += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.peek() {
                        Some(b',') => self.index += 1,
                        Some(b']') => {
                            self.index += 1;
                            return Ok(Value::Array(items));
                        }
                        _ => return Err(Invalid),
                    }
                }
            }
            b't' => self.literal(b"true").map(|_| Value::Bool(true)),
            b'f' => self.literal(b"false").map(|_| Value::Bool(false)),
            b'n' => self.literal(b"null").map(|_| Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(Invalid),
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.index;
        while let Some(b'0'..=b'9') = self.peek() {
            self.index += 1;
        }
        self.index - start
    }

    fn number(&mut self) -> Result<Value, Invalid> {
        let start = self.index;
        if self.peek() == Some(b'-') {
            self.index += 1;
        }
        match self.peek() {
            Some(b'0') => self.index += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(Invalid),
        }
        if self.peek() == Some(b'.') {
            self.index += 1;
            if self.digits() == 0 {
                return Err(Invalid);
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.index += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.index += 1;
            }
            if self.digits() == 0 {
                return Err(Invalid);
            }
        }
        Ok(Value::Number(self.text[start..self.index].to_owned()))
    }

    fn hex4(&mut self) -> Result<u16, Invalid> {
        let digits = self.bytes.get(self.index..self.index + 4).ok_or(Invalid)?;
        let mut unit: u16 = 0;
        for &digit in digits {
            let nibble = (digit as char).to_digit(16).ok_or(Invalid)?;
            unit = unit << 4 | nibble as u16;
        }
        self.index += 4;
        Ok(unit)
    }

    fn string(&mut self) -> Result<Vec<u16>, Invalid> {
        self.expect(b'"')?;
        let mut units = Vec::new();
        loop {
            let rest = &self.text[self.index..];
            let character = rest.chars().next().ok_or(Invalid)?;
            self.index += character.len_utf8();
            match character {
                '"' => return Ok(units),
                '\\' => {
                    let escaped = self.peek().ok_or(Invalid)?;
                    self.index += 1;
                    match escaped {
                        b'"' => units.push(0x22),
                        b'\\' => units.push(0x5c),
                        b'/' => units.push(0x2f),
                        b'b' => units.push(0x08),
                        b'f' => units.push(0x0c),
                        b'n' => units.push(0x0a),
                        b'r' => units.push(0x0d),
                        b't' => units.push(0x09),
                        b'u' => units.push(self.hex4()?),
                        _ => return Err(Invalid),
                    }
                }
                control if (control as u32) < 0x20 => return Err(Invalid),
                other => {
                    let mut buffer = [0u16; 2];
                    units.extend_from_slice(other.encode_utf16(&mut buffer));
                }
            }
        }
    }
}

/// The IEEE double of a number literal (`f64::INFINITY` on overflow).
pub fn number_value(literal: &str) -> Option<f64> {
    literal.parse::<f64>().ok()
}

/// `Number.prototype.toString` of a finite double.
pub fn format_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if !(1e-6..1e21).contains(&magnitude) {
        // Rust prints the shortest round-trip digits as `d.ddde<exp>`.
        let formatted = format!("{value:e}");
        let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
        if exponent.starts_with('-') {
            format!("{mantissa}e{exponent}")
        } else {
            format!("{mantissa}e+{exponent}")
        }
    } else {
        format!("{value}")
    }
}

/// `JSON.stringify` of a string (well-formed: lone surrogates escaped).
pub fn write_string(out: &mut Vec<u8>, units: &[u16]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xd800..=0xdbff).contains(&unit)
            && units
                .get(index + 1)
                .is_some_and(|low| (0xdc00..=0xdfff).contains(low))
        {
            let low = units[index + 1];
            let code = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
            let mut buffer = [0u8; 4];
            out.extend_from_slice(
                char::from_u32(code)
                    .unwrap_or('\u{fffd}')
                    .encode_utf8(&mut buffer)
                    .as_bytes(),
            );
            index += 2;
            continue;
        }
        index += 1;
        if (0xd800..=0xdfff).contains(&unit) {
            out.extend_from_slice(b"\\u");
            for shift in [12, 8, 4, 0] {
                out.push(HEX[usize::from(unit >> shift & 0xf)]);
            }
            continue;
        }
        match unit {
            0x22 => out.extend_from_slice(b"\\\""),
            0x5c => out.extend_from_slice(b"\\\\"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            0x0a => out.extend_from_slice(b"\\n"),
            0x0d => out.extend_from_slice(b"\\r"),
            0x09 => out.extend_from_slice(b"\\t"),
            control if control < 0x20 => {
                out.extend_from_slice(b"\\u00");
                out.push(HEX[usize::from(control >> 4)]);
                out.push(HEX[usize::from(control & 0xf)]);
            }
            other => {
                let mut buffer = [0u8; 4];
                let character = char::from_u32(u32::from(other)).unwrap_or('\u{fffd}');
                out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// ECMAScript array index: the canonical decimal form of an integer below
/// 2^32 - 1.
fn array_index(key: &[u16]) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.iter().all(|u| (0x30..=0x39).contains(u)) {
        return None;
    }
    if key.len() > 1 && key[0] == 0x30 {
        return None;
    }
    let value = key
        .iter()
        .fold(0u64, |acc, unit| acc * 10 + u64::from(unit - 0x30));
    (value < 4_294_967_295).then_some(value as u32)
}

/// The canonical context bytes: `JSON.stringify(canonicalize(context))`.
/// Only an object is a context.
pub fn canonical_context(value: &Value) -> Result<Vec<u8>, Invalid> {
    if !matches!(value, Value::Object(_)) {
        return Err(Invalid);
    }
    let mut out = Vec::new();
    canonical_value(&mut out, value, 0)?;
    Ok(out)
}

fn canonical_value(out: &mut Vec<u8>, value: &Value, depth: usize) -> Result<(), Invalid> {
    if depth > MAX_DEPTH {
        return Err(Invalid);
    }
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::String(units) => write_string(out, units),
        Value::Number(literal) => {
            let number = number_value(literal).ok_or(Invalid)?;
            if number.is_infinite() {
                // JSON.parse reads an overflowing literal as Infinity, which
                // JSON.stringify writes as null.
                out.extend_from_slice(b"null");
            } else if number.is_nan() {
                return Err(Invalid);
            } else {
                out.extend_from_slice(format_number(number).as_bytes());
            }
        }
        Value::Array(items) => {
            out.push(b'[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    out.push(b',');
                }
                canonical_value(out, item, depth + 1)?;
            }
            out.push(b']');
        }
        Value::Object(entries) => {
            let mut sorted: Vec<&(Vec<u16>, Value)> = entries.iter().collect();
            sorted.sort_by(|(a, _), (b, _)| match (array_index(a), array_index(b)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.cmp(b),
            });
            out.push(b'{');
            for (position, (key, item)) in sorted.into_iter().enumerate() {
                if position > 0 {
                    out.push(b',');
                }
                write_string(out, key);
                out.push(b':');
                canonical_value(out, item, depth + 1)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical(text: &str) -> String {
        String::from_utf8(canonical_context(&parse(text).unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn matches_ecmascript_ordering_and_numbers() {
        let raw = r#"{"2":"two","10":"ten","01":"one","z":[1e-7,1e-6,1e20,1e21,-0],"unicode":"<>&\u2028\u2029😃","nested":{"𐀀":1,"\ue000":2}}"#;
        assert_eq!(
            canonical(raw),
            "{\"2\":\"two\",\"10\":\"ten\",\"01\":\"one\",\"nested\":{\"\u{10000}\":1,\"\u{e000}\":2},\"unicode\":\"<>&\u{2028}\u{2029}😃\",\"z\":[1e-7,0.000001,100000000000000000000,1e+21,0]}"
        );
    }

    #[test]
    fn lone_surrogates_overflow_and_controls_stay_compatible() {
        let value = parse(r#"{"context":{"\ud800":1,"\udfff":"\ud800","pair":"\ud800\udc00","overflow":1e400,"control":"\b\f\n\r\t\u0001"}}"#).unwrap();
        let context = value.get("context").unwrap();
        assert_eq!(
            String::from_utf8(canonical_context(context).unwrap()).unwrap(),
            r#"{"control":"\b\f\n\r\t\u0001","overflow":null,"pair":"𐀀","\ud800":1,"\udfff":"\ud800"}"#
        );
    }

    #[test]
    fn javascript_number_strings() {
        for (input, expected) in [
            (1.0, "1"),
            (-1.5, "-1.5"),
            (0.1, "0.1"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e21, "1e+21"),
            (1.5e300, "1.5e+300"),
            (-2e-7, "-2e-7"),
            (5e-324, "5e-324"),
            (0.000001, "0.000001"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
        ] {
            assert_eq!(format_number(input), expected, "{input}");
        }
    }

    #[test]
    fn strict_grammar() {
        for bad in [
            "",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "\"\u{1}\"",
            "nul",
            "tru",
            "{\"a\" 1}",
            "[1 2]",
            "\"\\x\"",
            "\"\\u12\"",
            "{} {}",
            "{'a':1}",
            "NaN",
            "Infinity",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        for good in [
            " {} ",
            "[]",
            "-0",
            "1E+2",
            "\"\\/\"",
            "{\"a\":[true,false,null]}",
        ] {
            assert!(parse(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn duplicate_keys_keep_last_value() {
        let value = parse(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(value.get("a"), Some(&Value::Number("3".into())));
        assert_eq!(canonical(r#"{"b":2,"a":1,"a":3}"#), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn nesting_limit() {
        let ok = format!("{}{}", "[".repeat(65), "]".repeat(65));
        assert!(parse(&ok).is_ok());
        let deep = format!("{}{}", "[".repeat(66), "]".repeat(66));
        assert!(parse(&deep).is_err());
    }

    #[test]
    fn array_indices() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert_eq!(array_index(&units("0")), Some(0));
        assert_eq!(array_index(&units("4294967294")), Some(4_294_967_294));
        assert_eq!(array_index(&units("4294967295")), None);
        assert_eq!(array_index(&units("01")), None);
        assert_eq!(array_index(&units("-1")), None);
        assert_eq!(array_index(&units("")), None);
    }
}
