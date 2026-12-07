//! A minimal MIME reader for `.eml` messages (RFC 5322 / 2045-2047):
//! folded headers, encoded words, multipart bodies, base64 and
//! quoted-printable, and charsets. The body (text/plain preferred, else
//! text/html as text) becomes one page; attachments and attached messages
//! re-enter intake. Inline images under 10 KB (signature logos) are ignored.

use std::collections::BTreeMap;

use crate::text::{decode_charset, html_to_text, normalize_lines};

/// MIME nesting is bounded separately from intake's container depth.
const MAX_MIME_DEPTH: usize = 12;
/// Inline images below this size are decoration.
pub const MIN_INLINE_IMAGE: usize = 10 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Part {
    pub headers: Vec<(String, String)>,
    /// Lowercase `type/subtype`.
    pub content_type: String,
    pub params: BTreeMap<String, String>,
    pub disposition: Option<String>,
    pub filename: Option<String>,
    /// Body after the transfer encoding is undone.
    pub body: Vec<u8>,
    pub children: Vec<Part>,
}

impl Part {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// An attachment that re-enters intake.
#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// What intake takes from a message.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Summary headers, a blank line, then the body.
    pub text: String,
    pub attachments: Vec<Attachment>,
}

fn split_head_body(raw: &[u8]) -> (&[u8], &[u8]) {
    for (i, w) in raw.windows(2).enumerate() {
        if w == b"\n\n" {
            return (&raw[..i], &raw[i + 2..]);
        }
        if i + 4 <= raw.len() && &raw[i..i + 4] == b"\r\n\r\n" {
            return (&raw[..i], &raw[i + 4..]);
        }
    }
    (raw, &[])
}

fn b64_value(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some((c - b'A') as u32),
        b'a'..=b'z' => Some((c - b'a' + 26) as u32),
        b'0'..=b'9' => Some((c - b'0' + 52) as u32),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Lenient base64: whitespace and stray characters are skipped.
pub fn decode_base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in input {
        if c == b'=' {
            break;
        }
        let Some(v) = b64_value(c) else { continue };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// Quoted-printable (`underscore_space` for encoded words in headers).
pub fn decode_quoted_printable(input: &[u8], underscore_space: bool) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let c = input[i];
        if c == b'=' {
            if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if input.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if let (Some(a), Some(b)) = (
                input.get(i + 1).and_then(|&c| hex(c)),
                input.get(i + 2).and_then(|&c| hex(c)),
            ) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if underscore_space && c == b'_' {
            b' '
        } else {
            c
        });
        i += 1;
    }
    out
}

/// QF-4703 (security assessment 2026-11-10 WF-18): the longest header value
/// decoded; the rest is dropped (real headers are far shorter).
pub const MAX_HEADER_VALUE_BYTES: usize = 64 << 10;
/// An encoded word is at most 75 characters (RFC 2047 §2); a little slack.
const ENCODED_WORD_WINDOW: usize = 128;

/// The longest prefix of `s` of at most `max` bytes that ends on a character.
fn prefix_at_char(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Decodes RFC 2047 encoded words (`=?utf-8?B?...?=`) in a header value.
/// Each candidate word is parsed inside a short window, so a value full of
/// unterminated `=?` costs linear time.
pub fn decode_header(value: &str) -> String {
    let value = prefix_at_char(value, MAX_HEADER_VALUE_BYTES);
    let mut out = String::new();
    let mut rest = value;
    let mut last_was_word = false;
    while let Some(start) = rest.find("=?") {
        let (before, after) = rest.split_at(start);
        let window = prefix_at_char(after, ENCODED_WORD_WINDOW);
        let parsed = (|| {
            let mut it = window[2..].splitn(3, '?');
            let charset = it.next()?;
            let enc = it.next()?;
            let tail = it.next()?;
            let end = tail.find("?=")?;
            let data = &tail[..end];
            let bytes = match enc {
                "B" | "b" => decode_base64(data.as_bytes()),
                "Q" | "q" => decode_quoted_printable(data.as_bytes(), true),
                _ => return None,
            };
            let consumed = 2 + charset.len() + 1 + enc.len() + 1 + end + 2;
            Some((
                decode_charset(&bytes, Some(charset.split('*').next().unwrap_or(charset))),
                consumed,
            ))
        })();
        match parsed {
            Some((text, consumed)) => {
                // Whitespace between adjacent encoded words is dropped.
                if !(last_was_word && before.trim().is_empty()) {
                    out.push_str(before);
                }
                out.push_str(&text);
                rest = &after[consumed..];
                last_was_word = true;
            }
            None => {
                out.push_str(before);
                out.push_str("=?");
                rest = &after[2..];
                last_was_word = false;
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_headers(head: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(head);
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    headers
}

/// `type/subtype; a=b; c="d"` into the lowercase value and parameters
/// (RFC 2231 `name*=charset''value` included).
pub fn parse_params(value: &str) -> (String, BTreeMap<String, String>) {
    let mut parts = value.split(';');
    let main = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut params = BTreeMap::new();
    for p in parts {
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim().trim_matches('"').to_string();
        if let Some(base) = k.strip_suffix('*') {
            let decoded = match v.splitn(3, '\'').collect::<Vec<_>>().as_slice() {
                [charset, _lang, data] => decode_charset(&percent_decode(data), Some(charset)),
                _ => v.clone(),
            };
            params.insert(base.to_string(), decoded);
        } else {
            params.insert(k, decode_header(&v));
        }
    }
    (main, params)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = format!("--{boundary}");
    let d = delim.as_bytes();
    let mut parts = Vec::new();
    let mut starts: Vec<(usize, usize, bool)> = Vec::new(); // (line start, content start, closing)
    let mut i = 0;
    while i + d.len() <= body.len() {
        let at_line_start = i == 0 || body[i - 1] == b'\n';
        if at_line_start && &body[i..i + d.len()] == d {
            let closing = body.get(i + d.len()..i + d.len() + 2) == Some(b"--");
            let eol = body[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map(|p| i + p + 1)
                .unwrap_or(body.len());
            starts.push((i, eol, closing));
            if closing {
                break;
            }
            i = eol;
        } else {
            i += 1;
        }
    }
    for w in starts.windows(2) {
        let (_, content, closing) = w[0];
        if closing {
            break;
        }
        let mut end = w[1].0;
        // The line break before a delimiter belongs to the delimiter.
        if end > content && body[end - 1] == b'\n' {
            end -= 1;
            if end > content && body[end - 1] == b'\r' {
                end -= 1;
            }
        }
        parts.push(&body[content..end.max(content)]);
    }
    parts
}

/// Parses a MIME entity.
pub fn parse_part(raw: &[u8], depth: usize) -> Part {
    let (head, body) = split_head_body(raw);
    let headers = parse_headers(head);
    let mut part = Part {
        headers,
        ..Part::default()
    };
    let (ct, params) = parse_params(part.header("Content-Type").unwrap_or("text/plain"));
    part.content_type = if ct.is_empty() {
        "text/plain".into()
    } else {
        ct
    };
    part.params = params;
    if let Some(cd) = part.header("Content-Disposition") {
        let (disp, dparams) = parse_params(cd);
        part.disposition = Some(disp);
        part.filename = dparams.get("filename").cloned();
    }
    if part.filename.is_none() {
        part.filename = part.params.get("name").cloned();
    }
    if part.content_type.starts_with("multipart/")
        && depth < MAX_MIME_DEPTH
        && let Some(boundary) = part.params.get("boundary").cloned()
    {
        part.children = split_multipart(body, &boundary)
            .into_iter()
            .map(|p| parse_part(p, depth + 1))
            .collect();
        return part;
    }
    let cte = part
        .header("Content-Transfer-Encoding")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    part.body = match cte.as_str() {
        "base64" => decode_base64(body),
        "quoted-printable" => decode_quoted_printable(body, false),
        _ => body.to_vec(),
    };
    part
}

fn walk(
    p: &Part,
    plain: &mut Option<String>,
    html: &mut Option<String>,
    attachments: &mut Vec<Attachment>,
    counter: &mut usize,
) {
    if !p.children.is_empty() {
        for c in &p.children {
            walk(c, plain, html, attachments, counter);
        }
        return;
    }
    let attachment = p.disposition.as_deref() == Some("attachment") || p.filename.is_some();
    let charset = p.params.get("charset").map(String::as_str);
    match p.content_type.as_str() {
        "text/plain" if !attachment && plain.is_none() => {
            *plain = Some(decode_charset(&p.body, charset))
        }
        "text/html" if !attachment && html.is_none() => {
            *html = Some(html_to_text(&decode_charset(&p.body, charset)))
        }
        "text/plain" | "text/html" if !attachment => {}
        t => {
            let inline_image =
                t.starts_with("image/") && p.disposition.as_deref() != Some("attachment");
            if (inline_image && p.body.len() < MIN_INLINE_IMAGE) || p.body.is_empty() {
                return;
            }
            *counter += 1;
            let name = p
                .filename
                .clone()
                .unwrap_or_else(|| format!("attachment-{counter}"));
            attachments.push(Attachment {
                name,
                bytes: p.body.clone(),
            });
        }
    }
}

/// Reads a message: summary headers and body as text, plus attachments.
pub fn read_message(raw: &[u8]) -> Message {
    let root = parse_part(raw, 0);
    let (mut plain, mut html, mut attachments, mut counter) = (None, None, Vec::new(), 0usize);
    walk(&root, &mut plain, &mut html, &mut attachments, &mut counter);
    let mut text = String::new();
    for h in ["From", "To", "Cc", "Date", "Subject"] {
        if let Some(v) = root.header(h) {
            text.push_str(&format!("{h}: {}\n", decode_header(v)));
        }
    }
    let body = plain
        .map(|b| normalize_lines(&b))
        .or(html)
        .unwrap_or_default();
    if !body.is_empty() {
        text.push('\n');
        text.push_str(&body);
    }
    Message {
        text: text.trim_end().to_string(),
        attachments,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings_decode() {
        assert_eq!(decode_base64(b"SGVs\r\nbG8="), b"Hello");
        assert_eq!(
            decode_quoted_printable(b"caf=C3=A9 =\r\nlatte", false),
            "café latte".as_bytes()
        );
        assert_eq!(
            decode_header("=?utf-8?B?SGVsbG8=?= =?ISO-8859-1?Q?caf=E9?= world"),
            "Hellocafé world"
        );
        let (ct, p) = parse_params("attachment; filename*=utf-8''r%C3%A9sum%C3%A9.pdf");
        assert_eq!(
            (ct.as_str(), p.get("filename").map(String::as_str)),
            ("attachment", Some("résumé.pdf"))
        );
    }

    #[test]
    fn multipart_message_gives_body_and_attachments() {
        let raw = b"From: =?utf-8?Q?Jos=C3=A9?= <j@example.com>\r\nTo: a@example.com\r\nSubject: Invoice\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"XX\"\r\n\r\npreamble\r\n--XX\r\nContent-Type: multipart/alternative; boundary=YY\r\n\r\n--YY\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nPlease pay =E2=82=AC10.\r\n--YY\r\nContent-Type: text/html\r\n\r\n<p>Please pay</p>\r\n--YY--\r\n--XX\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--XX\r\nContent-Type: application/pdf; name=\"inv.pdf\"\r\nContent-Disposition: attachment; filename=\"inv.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjcK\r\n--XX--\r\n";
        let m = read_message(raw);
        assert!(
            m.text.starts_with(
                "From: José <j@example.com>\nTo: a@example.com\nSubject: Invoice\n\nPlease pay €10."
            ),
            "{}",
            m.text
        );
        assert_eq!(m.attachments.len(), 1, "the tiny inline logo is ignored");
        assert_eq!(m.attachments[0].name, "inv.pdf");
        assert_eq!(m.attachments[0].bytes, b"%PDF-1.7\n");
    }

    #[test]
    fn html_only_body_is_text() {
        let m = read_message(b"From: a@b.c\nSubject: x\nContent-Type: text/html; charset=iso-8859-1\n\n<b>Caf\xe9</b><br>ok");
        assert_eq!(m.text, "From: a@b.c\nSubject: x\n\nCafé\nok");
    }
}

#[cfg(test)]
mod wf18_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn unterminated_encoded_words_cost_linear_time() {
        let value = "=?a?B?x".repeat(300_000); // 2.1 MB
        let started = Instant::now();
        let decoded = decode_header(&value);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(decoded.len() <= MAX_HEADER_VALUE_BYTES + 8);
        assert_eq!(decode_header("=?utf-8?B?aGVsbG8=?= world"), "hello world");
    }
}
