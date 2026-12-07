//! Small helpers shared by the renderers: escaping, number formatting,
//! deterministic IDs, ZIP packaging and the spreadsheet-injection guard.

use std::borrow::Cow;
use std::io::Write;

use ocr_core::{BoxN, Geometry, Page, PixelBox, Polygon};
use sha2::{Digest, Sha256};

/// Whether XML 1.0 allows the character at all.
fn xml_allowed(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && !matches!(c, '\u{FFFE}' | '\u{FFFF}'))
}

/// Escapes text for XML/HTML content or (with `attr`) a double-quoted
/// attribute, dropping characters XML cannot hold.
pub fn xml_escape(text: &str, attr: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            '\t' if attr => out.push_str("&#9;"),
            '\r' => out.push_str("&#13;"),
            c if xml_allowed(c) => out.push(c),
            _ => {}
        }
    }
    out
}

/// A fixed-point number with trailing zeros trimmed (`1.5`, `2`, `-0.25`).
pub fn num(value: f64, decimals: usize) -> String {
    let value = if value.is_finite() { value } else { 0.0 };
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text.as_str()
    };
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

/// An `f32` widened to the `f64` with the same shortest decimal form, so
/// JSON shows `0.1` rather than `0.10000000149011612`.
pub fn wide(value: f32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    value.to_string().parse().unwrap_or(0.0)
}

/// Rounds to `decimals` places as an `f64` (for JSON numbers).
pub fn round(value: f64, decimals: i32) -> f64 {
    let scale = 10f64.powi(decimals);
    let r = (value * scale).round() / scale;
    if r == 0.0 { 0.0 } else { r }
}

/// A confidence in 0..=1, clamped.
pub fn unit(conf: f32) -> f64 {
    if conf.is_finite() {
        wide(conf.clamp(0.0, 1.0))
    } else {
        0.0
    }
}

/// The polygon of a geometry, or its box corners when the polygon is missing.
pub fn polygon(g: &Geometry) -> Polygon {
    if g.polygon.len() >= 3 {
        g.polygon.clone()
    } else {
        g.bbox.corners().into()
    }
}

/// The page's reference image size in pixels (never zero).
pub fn page_px(page: &Page) -> (u32, u32) {
    (page.size.width_px.max(1), page.size.height_px.max(1))
}

/// A page box in reference-image pixels, rounded outwards. Products within
/// 0.001 px of a whole pixel snap to it first, so `f32` noise (0.6 × 800 =
/// 480.00002) does not grow a box by a pixel.
pub fn px(page: &Page, b: &BoxN) -> PixelBox {
    let (w, h) = page_px(page);
    let lo = |v: f32, size: u32| {
        ((f64::from(v) * f64::from(size) + 1e-3).floor().max(0.0) as u32).min(size)
    };
    let hi = |v: f32, size: u32| {
        ((f64::from(v) * f64::from(size) - 1e-3).ceil().max(0.0) as u32).min(size)
    };
    let (x0, y0) = (lo(b.x0, w), lo(b.y0, h));
    PixelBox {
        x0,
        y0,
        x1: hi(b.x1, w).max(x0),
        y1: hi(b.y1, h).max(y0),
    }
}

/// A deterministic UUID-shaped ID from the page, the kind of element and its
/// index on the page.
pub fn stable_id(page_no: u32, kind: &str, index: usize) -> String {
    let digest = Sha256::digest(format!("ocr-render:{page_no}:{kind}:{index}").as_bytes());
    let mut b: [u8; 16] = digest[..16].try_into().expect("16 bytes");
    b[6] = (b[6] & 0x0f) | 0x50; // version nibble, as a name-based UUID
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// A file-name stem without path separators or control characters.
pub fn safe_file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .chars()
        .take(120)
        .collect();
    if cleaned.is_empty() {
        "result".into()
    } else {
        cleaned
    }
}

/// A decimal string that spreadsheets should store as a number: an optional
/// minus, digits without a leading zero (so IDs like `007` stay text), an
/// optional fraction, at most 15 significant digits (what a double keeps).
pub fn numeric(text: &str) -> Option<&str> {
    let t = text.trim();
    let body = t.strip_prefix('-').unwrap_or(t);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || (int.len() > 1 && int.starts_with('0')) {
        return None;
    }
    if let Some(f) = frac
        && !digits(f)
    {
        return None;
    }
    let significant = int.trim_start_matches('0').len() + frac.map_or(0, str::len);
    (significant <= 15).then_some(t)
}

/// Architecture §12 spreadsheet-injection guard: text that a spreadsheet
/// could read as a formula gets a leading apostrophe. Apply it only to text
/// cells; typed numeric cells never pass through here.
pub fn guard_cell(text: &str) -> Cow<'_, str> {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        Cow::Owned(format!("'{text}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Zlib (Flate) compression at the default level; deterministic.
pub fn flate(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

/// A deterministic ZIP (fixed 1980 timestamps, deflated members in the order
/// given).
pub fn zip(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    for (name, bytes) in members {
        writer.start_file(*name, options).expect("zip member");
        writer.write_all(bytes).expect("writing to memory");
    }
    writer.finish().expect("writing to memory").into_inner()
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Read;

    /// Every member of a ZIP, concatenated as text (for content checks).
    pub fn zip_text(bytes: &[u8]) -> String {
        zip_members(bytes)
            .into_iter()
            .map(|(_, b)| String::from_utf8_lossy(&b).into_owned())
            .collect()
    }

    pub fn zip_members(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("valid zip");
        (0..archive.len())
            .map(|i| {
                let mut file = archive.by_index(i).unwrap();
                let mut data = Vec::new();
                file.read_to_end(&mut data).unwrap();
                (file.name().unwrap().into_owned(), data)
            })
            .collect()
    }

    #[test]
    fn numbers_format_without_trailing_zeros() {
        assert_eq!(num(1.5, 3), "1.5");
        assert_eq!(num(2.0, 3), "2");
        assert_eq!(num(-0.0001, 3), "0");
        assert_eq!(num(12.3456, 2), "12.35");
        assert_eq!(wide(0.1), 0.1);
    }

    #[test]
    fn pixel_boxes_ignore_float_noise() {
        let page = crate::fixture::scripts_page();
        let b = px(&page, &BoxN::new(0.30, 0.30, 0.60, 0.34));
        assert_eq!((b.x0, b.y0, b.x1, b.y1), (240, 300, 480, 340));
        let b = px(&page, &BoxN::new(0.3001, 0.0, 0.6001, 1.0));
        assert_eq!((b.x0, b.x1, b.y1), (240, 481, 1000));
    }

    #[test]
    fn stable_ids_are_uuid_shaped_and_deterministic() {
        let a = stable_id(1, "WORD", 0);
        assert_eq!(a, stable_id(1, "WORD", 0));
        assert_ne!(a, stable_id(1, "WORD", 1));
        assert_ne!(a, stable_id(2, "WORD", 0));
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('5'));
    }

    #[test]
    fn spreadsheet_guard_prefixes_formula_starts_only() {
        for risky in ["=SUM(A1)", "+1", "-x", "@cmd", "\tx", "\rx"] {
            assert_eq!(guard_cell(risky), format!("'{risky}"));
        }
        for safe in ["Total", "1.50", "", "a=b", "'quoted"] {
            assert_eq!(guard_cell(safe), safe);
        }
    }

    #[test]
    fn numeric_strings_are_plain_decimals() {
        for n in ["0", "12", "-5", "11800.00", "0.25", "-0.5"] {
            assert_eq!(numeric(n), Some(n), "{n}");
        }
        for t in [
            "007",
            "1,234.00",
            "1e5",
            "+5",
            "",
            "-",
            "1.",
            ".5",
            "12a",
            "1234567890123456",
            "INV-2041",
        ] {
            assert_eq!(numeric(t), None, "{t}");
        }
    }

    #[test]
    fn xml_escape_drops_invalid_characters() {
        assert_eq!(
            xml_escape("a<b>&\"c\"\u{0}\u{1}d", false),
            "a&lt;b&gt;&amp;\"c\"d"
        );
        assert_eq!(xml_escape("\"x\"\n", true), "&quot;x&quot;&#10;");
    }

    #[test]
    fn zip_is_deterministic() {
        let a = zip(&[("a.txt", b"hello"), ("b/c.xml", b"<x/>")]);
        assert_eq!(a, zip(&[("a.txt", b"hello"), ("b/c.xml", b"<x/>")]));
        let members = zip_members(&a);
        assert_eq!(members[1], ("b/c.xml".to_owned(), b"<x/>".to_vec()));
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn file_stems_are_safe() {
        assert_eq!(safe_file_stem("../a/b"), "_a_b");
        assert_eq!(safe_file_stem(""), "result");
        assert_eq!(safe_file_stem("scan 1"), "scan 1");
    }
}
