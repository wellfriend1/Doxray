//! Text helpers: character decoding, HTML to text, and the estimated word
//! geometry used for native text that has no rendered positions.

use ocr_core::{BoxN, NativeWord};

/// Decodes bytes in a named charset (WHATWG labels), falling back to UTF-8
/// with replacement characters.
pub fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let enc = charset
        .and_then(|c| encoding_rs::Encoding::for_label(c.trim().as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    enc.decode(bytes).0.into_owned()
}

/// Decodes text that may carry a UTF-8 or UTF-16 byte-order mark, or be
/// UTF-16 without one (every other byte zero). `None` when it is not text
/// (shared with the API, `ocr_core::file_types`).
pub use ocr_core::file_types::decode_text_file;

fn decode_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let n = name.strip_prefix('#')?;
            let code = match n.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Plain text from HTML: scripts and styles dropped, block elements become
/// line breaks, entities decoded, runs of spaces collapsed.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let end = lower[i..]
                .find('>')
                .map(|e| i + e + 1)
                .unwrap_or(bytes.len());
            let tag = &lower[i + 1..end.saturating_sub(1).max(i + 1)];
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if (name == "script" || name == "style") && !tag.starts_with('/') {
                let close = format!("</{name}");
                i = lower[end..]
                    .find(&close)
                    .map(|p| end + p)
                    .unwrap_or(bytes.len());
                continue;
            }
            if matches!(
                name.as_str(),
                "br" | "p"
                    | "div"
                    | "tr"
                    | "li"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "table"
                    | "blockquote"
            ) {
                out.push('\n');
            } else if matches!(name.as_str(), "td" | "th") {
                out.push(' ');
            }
            i = end;
        } else if bytes[i] == b'&' {
            // QF-4703 (WF-18): look for `;` only where an entity can end.
            let end = bytes[i..bytes.len().min(i + 12)]
                .iter()
                .position(|&b| b == b';')
                .filter(|&e| e <= 10)
                .map(|e| i + e);
            match end.and_then(|e| decode_entity(&html[i + 1..e]).map(|c| (c, e))) {
                Some((c, e)) => {
                    out.push(c);
                    i = e + 1;
                }
                None => {
                    out.push('&');
                    i += 1;
                }
            }
        } else {
            let next = html[i..]
                .find(['<', '&'])
                .map(|p| i + p)
                .unwrap_or(bytes.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    normalize_lines(&out)
}

/// Collapses spaces within lines and blank-line runs.
pub fn normalize_lines(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let mut out: Vec<String> = Vec::new();
    for l in lines {
        if l.is_empty() && out.last().is_none_or(|p| p.is_empty()) {
            continue;
        }
        out.push(l);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Characters per line and lines per page of the estimated layout.
const COLUMNS: usize = 90;
const ROWS: usize = 66;

/// Words of native text laid out on an estimated grid inside `area`
/// (page-relative): each line of `text` wraps at 90 characters, and the
/// lines fill 66 rows (rows shrink when there are more). Office documents,
/// e-mail and CSV text carry no rendered positions, so these boxes only
/// keep reading order and relative placement; they are not measurements.
/// QF-4703 (WF-18): the most words and rows one flowed page carries; the rest
/// of an oversized text is left out (a page holds a few thousand words).
pub const MAX_FLOW_WORDS: usize = 200_000;
pub const MAX_FLOW_ROWS: usize = 50_000;

pub fn flow_words(text: &str, area: BoxN) -> Vec<NativeWord> {
    let mut rows: Vec<Vec<(usize, &str)>> = Vec::new();
    let mut words = 0usize;
    'lines: for line in text.lines() {
        if rows.len() >= MAX_FLOW_ROWS || words >= MAX_FLOW_WORDS {
            break;
        }
        let mut row: Vec<(usize, &str)> = Vec::new();
        let mut col = 0usize;
        for word in line.split_whitespace() {
            if words >= MAX_FLOW_WORDS || rows.len() >= MAX_FLOW_ROWS {
                rows.push(row);
                break 'lines;
            }
            words += 1;
            let len = word.chars().count();
            if col > 0 && col + 1 + len > COLUMNS {
                rows.push(std::mem::take(&mut row));
                col = 0;
            }
            if col > 0 {
                col += 1;
            }
            row.push((col, word));
            col += len;
        }
        rows.push(row);
    }
    let n_rows = rows.len().max(ROWS) as f32;
    let (cw, rh) = (area.width() / COLUMNS as f32, area.height() / n_rows);
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for &(col, word) in row {
            let len = word.chars().count().min(COLUMNS) as f32;
            let x0 = area.x0 + col as f32 * cw;
            let y0 = area.y0 + r as f32 * rh;
            out.push(NativeWord {
                text: word.to_string(),
                bbox: BoxN::new(x0, y0 + rh * 0.15, x0 + len * cw, y0 + rh * 0.85),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_and_boms_decode() {
        let s = "a;b\n1;2";
        let mut le = vec![0xFF, 0xFE];
        le.extend(s.encode_utf16().flat_map(|u| u.to_le_bytes()));
        assert_eq!(decode_text_file(&le).as_deref(), Some(s));
        let no_bom: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_text_file(&no_bom).as_deref(), Some(s));
        assert_eq!(
            decode_text_file(b"\xEF\xBB\xBFhello").as_deref(),
            Some("hello")
        );
        assert_eq!(decode_text_file(b"MZ\x90\x00\x03\x00\x00\x00"), None);
        assert_eq!(decode_charset(b"caf\xe9", Some("iso-8859-1")), "café");
    }

    #[test]
    fn html_becomes_text() {
        let t = html_to_text(
            "<html><style>p{}</style><p>Hello&nbsp;<b>world</b> &amp; you</p><div>Line&#32;2</div><script>x()</script></html>",
        );
        // Block elements separate with a blank line at most.
        assert_eq!(t, "Hello world & you\n\nLine 2");
    }

    #[test]
    fn flow_words_keep_order_inside_the_area() {
        let w = flow_words("one two\nthree", BoxN::new(0.1, 0.1, 0.9, 0.9));
        assert_eq!(
            w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(),
            ["one", "two", "three"]
        );
        assert!(w[1].bbox.x0 > w[0].bbox.x1 && w[2].bbox.y0 > w[0].bbox.y1);
        assert!(w.iter().all(|w| w.bbox.x0 >= 0.1 && w.bbox.y1 <= 0.9));
    }
}

#[cfg(test)]
mod wf18_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn ampersands_and_huge_texts_stay_bounded() {
        let html = "&".repeat(2_000_000);
        let started = Instant::now();
        let text = html_to_text(&html);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(text.trim().len(), 2_000_000);
        assert_eq!(html_to_text("a&amp;b").trim(), "a&b");
        let many = "a ".repeat(1_000_000);
        let words = flow_words(&many, BoxN::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(words.len(), MAX_FLOW_WORDS);
        let rows = "a\n".repeat(1_000_000);
        assert!(flow_words(&rows, BoxN::new(0.0, 0.0, 1.0, 1.0)).len() <= MAX_FLOW_ROWS);
    }
}
