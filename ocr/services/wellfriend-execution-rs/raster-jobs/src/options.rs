//! Original ECMAScript image option and public result semantics.
use serde_json::{Map, Value};
use std::path::Path;

pub fn whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}
fn trim(s: &str) -> &str {
    s.trim_matches(whitespace)
}
pub fn string(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(Value::String(s)) if !trim(s).is_empty() => trim(s).to_owned(),
        _ => fallback.to_owned(),
    }
}
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(v) => v.to_string(),
        Value::String(v) => v.clone(),
        Value::Number(v) => {
            let n = v.as_f64().unwrap_or(f64::NAN);
            if !n.is_finite() {
                "NaN".into()
            } else if n == 0.0 {
                "0".into()
            } else {
                crate::js_number(n)
            }
        }
        Value::Object(_) => "[object Object]".into(),
        Value::Array(v) => v
            .iter()
            .map(|v| {
                if v.is_null() {
                    String::new()
                } else {
                    js_string(v)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
    }
}
pub fn integer(value: Option<&Value>, fallback: f64) -> f64 {
    let raw = value
        .filter(|v| !v.is_null())
        .map(js_string)
        .unwrap_or_default();
    let raw = raw.trim_start_matches(whitespace);
    let (negative, tail) = if let Some(s) = raw.strip_prefix('-') {
        (true, s)
    } else {
        (false, raw.strip_prefix('+').unwrap_or(raw))
    };
    let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return fallback;
    }
    let value = tail[..digits].parse::<f64>().unwrap_or(f64::INFINITY);
    if !value.is_finite() {
        fallback
    } else if negative {
        -value
    } else {
        value
    }
}
// ECMAScript parseFloat accepts a decimal prefix; an incomplete exponent is
// discarded, while non-finite results use the original safeFloat fallback.
pub fn float(value: Option<&Value>, fallback: f64) -> f64 {
    let raw = value
        .filter(|v| !v.is_null())
        .map(js_string)
        .unwrap_or_default();
    let raw = raw.trim_start_matches(whitespace);
    let bytes = raw.as_bytes();
    let mut end = usize::from(bytes.first().is_some_and(|c| matches!(c, b'+' | b'-')));
    let mut digits = 0;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
        digits += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return fallback;
    }
    if bytes.get(end).is_some_and(|c| matches!(c, b'e' | b'E')) {
        let mut exponent = end + 1;
        if bytes
            .get(exponent)
            .is_some_and(|c| matches!(c, b'+' | b'-'))
        {
            exponent += 1;
        }
        let start = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent > start {
            end = exponent;
        }
    }
    match raw[..end].parse::<f64>() {
        Ok(value) if value.is_finite() => {
            if value == 0.0 {
                0.0
            } else {
                value
            }
        }
        _ => fallback,
    }
}
pub fn boolean(value: Option<&Value>, fallback: bool) -> bool {
    if let Some(Value::Bool(v)) = value {
        return *v;
    }
    let text = value
        .filter(|v| !v.is_null())
        .map(js_string)
        .unwrap_or_default()
        .to_lowercase();
    match text.as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => fallback,
    }
}
pub fn normalize_format(value: &str, fallback: &str) -> String {
    let format = trim(value).to_lowercase();
    match format.as_str() {
        "jpg" => "jpeg".into(),
        "jpeg" | "png" | "webp" | "avif" | "tiff" => format,
        _ => fallback.into(),
    }
}
pub fn output_format(params: &Map<String, Value>, input: &str) -> String {
    let raw = string(params.get("outputFormat"), "same").to_lowercase();
    if raw == "same" {
        input.to_owned()
    } else {
        normalize_format(&raw, input)
    }
}
pub fn quality(params: &Map<String, Value>, format: &str, fallback: u8) -> u8 {
    if let Some(value) = params.get("quality").filter(|v| !v.is_null()) {
        if !trim(&js_string(value)).is_empty() {
            let value = integer(Some(value), f64::NAN);
            if value.is_finite() {
                return value.clamp(1.0, 100.0) as u8;
            }
        }
    }
    if let Some(preset) = params.get("preset").filter(|v| !v.is_null()) {
        let preset = string(Some(preset), "recommended");
        return match (format, preset.as_str()) {
            ("avif", "smaller") => 42,
            ("avif", "high-quality") => 68,
            ("avif", _) => 55,
            (_, "smaller") => 72,
            (_, "high-quality") => 90,
            _ => 82,
        };
    }
    fallback.clamp(1, 100)
}
pub fn background(params: &Map<String, Value>) -> [u8; 3] {
    let raw = string(params.get("background"), "#ffffff");
    if raw.len() != 7
        || !raw.starts_with('#')
        || !raw.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return [255; 3];
    }
    [
        u8::from_str_radix(&raw[1..3], 16).unwrap(),
        u8::from_str_radix(&raw[3..5], 16).unwrap(),
        u8::from_str_radix(&raw[5..7], 16).unwrap(),
    ]
}
pub(super) fn stem(value: &str, fallback: &str) -> String {
    let raw = if trim(value).is_empty() {
        fallback
    } else {
        trim(value)
    };
    let name = Path::new(raw)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback);
    let mut cleaned = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || "._".contains(c) {
            cleaned.push(c);
            dash = false;
        } else if !dash {
            cleaned.push('-');
            dash = true;
        }
    }
    let cleaned = cleaned.trim_matches('-');
    let cleaned = &cleaned[..cleaned.len().min(80)];
    if cleaned.is_empty() {
        fallback.into()
    } else {
        cleaned.into()
    }
}
pub fn filename(params: &Map<String, Value>, input: &Path, tool: &str, format: &str) -> String {
    let source = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(tool);
    let input = stem(&string(params.get("inputName"), source), source);
    let output = stem(&string(params.get("outputName"), &input), &input);
    let suffix = match tool {
        "resize-image" => "resized",
        "crop-image" => "cropped",
        "rotate-image" => "rotated",
        "watermark-image" => "watermarked",
        "convert-to-jpg" | "convert-from-jpg" => "converted",
        _ => "output",
    };
    format!(
        "{output}-{suffix}.{}",
        if format == "jpeg" { "jpg" } else { format }
    )
}
pub fn display_format(format: &str) -> String {
    if format == "jpeg" {
        "JPG".into()
    } else {
        format.to_uppercase()
    }
}
pub fn format_bytes(size: u64) -> String {
    let units = ["B", "KB", "MB", "GB"];
    let mut denominator = 1u64;
    let mut index = 0;
    while size >= denominator * 1024 && index < 3 {
        denominator *= 1024;
        index += 1;
    }
    // Sizes and powers of 1024 are exact binary64 here. toFixed chooses the
    // larger integer on ties; formatting Rust floats would use ties-to-even.
    if index == 0 {
        return format!("{size} B");
    }
    let tenths = (size * 10 + denominator / 2) / denominator;
    format!("{}.{:01} {}", tenths / 10, tenths % 10, units[index])
}
pub fn allowed(tool: &str, key: &str) -> bool {
    matches!(key, "quality" | "preset" | "outputName" | "inputName")
        || match tool {
            "resize-image" => matches!(
                key,
                "mode"
                    | "maintainAspect"
                    | "noEnlarge"
                    | "fit"
                    | "kernel"
                    | "width"
                    | "height"
                    | "percentage"
                    | "outputFormat"
                    | "background"
            ),
            "crop-image" => matches!(
                key,
                "x" | "y" | "width" | "height" | "outputFormat" | "background"
            ),
            "rotate-image" => matches!(key, "action" | "angle" | "outputFormat" | "background"),
            "watermark-image" => matches!(
                key,
                "mode"
                    | "text"
                    | "fontSize"
                    | "color"
                    | "position"
                    | "positionMode"
                    | "xPercent"
                    | "yPercent"
                    | "opacity"
                    | "margin"
                    | "scale"
                    | "pattern"
                    | "tile"
                    | "tileSpacing"
                    | "rotation"
                    | "outputFormat"
                    | "background"
                    | "assets"
            ),
            "convert-to-jpg" => key == "background",
            "convert-from-jpg" => key == "targetFormat",
            _ => false,
        }
}
