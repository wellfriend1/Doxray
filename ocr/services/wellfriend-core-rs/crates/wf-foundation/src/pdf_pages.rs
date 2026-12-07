//! Bounded PDF page counting (security assessment 2026-11-10 WF-27, WF-124).
//!
//! Counting pages must never load an untrusted PDF without limits: a small
//! upload whose object stream is a zlib bomb, or whose arrays nest without
//! end, would otherwise run the process out of memory or stack before any
//! admission. This scanner reads the file once, keeps no object graph, inflates
//! only object streams (`/Type /ObjStm`, where modern files keep their page
//! objects) within a fixed byte budget, and refuses nesting deeper than
//! [`MAX_NESTING`]. The count is the larger of the largest `/Count` of a
//! `/Type /Pages` node and the number of `/Type /Page` objects, so neither a
//! lowered `/Count` nor pages hidden in object streams lowers it. `None`
//! means the pages could not be counted within the limits: callers treat the
//! file as over any free page limit instead of guessing.

use std::io::Read;

/// Bytes all inflated object streams of one file may take together.
pub const MAX_INFLATED_BYTES: u64 = 64 << 20;
/// Deepest dictionary/array nesting accepted.
pub const MAX_NESTING: usize = 100;

#[derive(Default)]
struct Totals {
    max_count: u64,
    page_objects: u64,
    budget_used: u64,
}

#[derive(Default)]
struct Dict {
    type_name: Option<Vec<u8>>,
    count: Option<u64>,
    last_key: Option<Vec<u8>>,
    flate: bool,
}

enum Frame {
    Dict(Dict),
    Array,
}

/// The pages of a PDF, or `None` when they cannot be counted within limits.
pub fn count(bytes: &[u8]) -> Option<u64> {
    let mut totals = Totals::default();
    scan(bytes, &mut totals, true).ok()?;
    let pages = totals.max_count.max(totals.page_objects);
    (pages > 0).then_some(pages)
}

/// Whether a PDF stays within the limits a full parser needs (object stream
/// sizes and nesting), whatever its page count.
pub fn within_limits(bytes: &[u8]) -> bool {
    let mut totals = Totals::default();
    scan(bytes, &mut totals, true).is_ok()
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b'\x0c' | b'\0')
}

fn is_delimiter(byte: u8) -> bool {
    is_whitespace(byte) || matches!(byte, b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'/' | b'%' | b'{' | b'}')
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A name after its `/`, with `#xx` escapes decoded, and where it ends.
fn read_name(bytes: &[u8], mut at: usize) -> (Vec<u8>, usize) {
    let mut name = Vec::new();
    while at < bytes.len() && !is_delimiter(bytes[at]) {
        if bytes[at] == b'#'
            && at + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[at + 1]), hex(bytes[at + 2]))
        {
            name.push(high * 16 + low);
            at += 3;
            continue;
        }
        name.push(bytes[at]);
        at += 1;
    }
    (name, at)
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= haystack.len() {
        return None;
    }
    haystack[from..].windows(needle.len()).position(|window| window == needle).map(|at| at + from)
}

fn top_dict(stack: &mut [Frame]) -> Option<&mut Dict> {
    match stack.last_mut() {
        Some(Frame::Dict(dict)) => Some(dict),
        _ => None,
    }
}

/// A value was read in the current dictionary: its key is used up.
fn value_read(stack: &mut [Frame]) {
    if let Some(dict) = top_dict(stack) {
        dict.last_key = None;
    }
}

fn scan(bytes: &[u8], totals: &mut Totals, streams_allowed: bool) -> Result<(), ()> {
    let mut stack: Vec<Frame> = Vec::new();
    // The last top-level dictionary closed, for a stream that follows it.
    let mut last_closed: Option<Dict> = None;
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if is_whitespace(byte) {
            at += 1;
            continue;
        }
        match byte {
            b'%' => {
                while at < bytes.len() && bytes[at] != b'\n' && bytes[at] != b'\r' {
                    at += 1;
                }
            }
            b'(' => {
                let mut depth = 0usize;
                while at < bytes.len() {
                    match bytes[at] {
                        b'\\' => at += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                at += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    at += 1;
                }
                value_read(&mut stack);
            }
            b'<' if bytes.get(at + 1) == Some(&b'<') => {
                if stack.len() >= MAX_NESTING {
                    return Err(());
                }
                stack.push(Frame::Dict(Dict::default()));
                at += 2;
            }
            b'<' => {
                at = find(bytes, b">", at).map_or(bytes.len(), |end| end + 1);
                value_read(&mut stack);
            }
            b'>' if bytes.get(at + 1) == Some(&b'>') => {
                at += 2;
                if let Some(Frame::Dict(dict)) = stack.pop() {
                    match dict.type_name.as_deref() {
                        Some(b"Pages") => totals.max_count = totals.max_count.max(dict.count.unwrap_or(0)),
                        Some(b"Page") => totals.page_objects += 1,
                        _ => {}
                    }
                    let flate = dict.flate;
                    if stack.is_empty() {
                        last_closed = Some(dict);
                    } else {
                        value_read(&mut stack);
                        if flate && let Some(parent) = top_dict(&mut stack) {
                            parent.flate |= flate;
                        }
                    }
                }
            }
            b'[' => {
                if stack.len() >= MAX_NESTING {
                    return Err(());
                }
                stack.push(Frame::Array);
                at += 1;
            }
            b']' => {
                if let Some(Frame::Array) = stack.last() {
                    stack.pop();
                }
                value_read(&mut stack);
                at += 1;
            }
            b'/' => {
                let (name, end) = read_name(bytes, at + 1);
                at = end;
                if name == b"FlateDecode" {
                    for frame in stack.iter_mut().rev() {
                        if let Frame::Dict(dict) = frame {
                            dict.flate = true;
                            break;
                        }
                    }
                }
                if let Some(dict) = top_dict(&mut stack) {
                    match dict.last_key.take() {
                        None => dict.last_key = Some(name),
                        Some(key) if key == b"Type" => dict.type_name = Some(name),
                        Some(_) => {}
                    }
                }
            }
            _ => {
                let start = at;
                while at < bytes.len() && !is_delimiter(bytes[at]) {
                    at += 1;
                }
                if at == start {
                    at += 1;
                    continue;
                }
                let token = &bytes[start..at];
                if token == b"stream" && stack.is_empty() {
                    if !streams_allowed {
                        return Err(());
                    }
                    // The data starts after the end of line.
                    let mut data_start = at;
                    if bytes.get(data_start) == Some(&b'\r') {
                        data_start += 1;
                    }
                    if bytes.get(data_start) == Some(&b'\n') {
                        data_start += 1;
                    }
                    let data_end = find(bytes, b"endstream", data_start).unwrap_or(bytes.len());
                    let dict = last_closed.take().unwrap_or_default();
                    if dict.type_name.as_deref() == Some(b"ObjStm") {
                        let data = &bytes[data_start..data_end];
                        let inflated = if dict.flate { inflate(data, totals)? } else { data.to_vec() };
                        scan(&inflated, totals, false)?;
                    }
                    at = (data_end + b"endstream".len()).min(bytes.len());
                    continue;
                }
                if let Some(dict) = top_dict(&mut stack) {
                    if dict.last_key.as_deref() == Some(b"Count")
                        && let Ok(text) = std::str::from_utf8(token)
                        && let Ok(value) = text.parse::<u64>()
                    {
                        dict.count = Some(value);
                    }
                    if token != b"R" {
                        dict.last_key = None;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Inflates one object stream within the file's remaining budget.
fn inflate(data: &[u8], totals: &mut Totals) -> Result<Vec<u8>, ()> {
    let remaining = MAX_INFLATED_BYTES.saturating_sub(totals.budget_used);
    let mut out = Vec::new();
    let mut reader = flate2::read::ZlibDecoder::new(data).take(remaining + 1);
    // A corrupt stream counts what inflated before the damage.
    let _ = reader.read_to_end(&mut out);
    if out.len() as u64 > remaining {
        return Err(());
    }
    totals.budget_used += out.len() as u64;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn plain(pages: usize, count: usize) -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n".to_vec();
        pdf.extend(format!("2 0 obj << /Type /Pages /Kids [3 0 R] /Count {count} >> endobj\n").as_bytes());
        for i in 0..pages {
            pdf.extend(format!("{} 0 obj << /Type /Page /Parent 2 0 R /Resources << /Font << /F1 9 0 R >> >> >> endobj\n", 3 + i).as_bytes());
        }
        pdf.extend(b"trailer << /Root 1 0 R >>\n%%EOF\n");
        pdf
    }

    #[test]
    fn counts_plain_pages_and_never_less_than_the_page_objects() {
        assert_eq!(count(&plain(3, 3)), Some(3));
        assert_eq!(count(&plain(5, 1)), Some(5), "a lowered /Count does not lower the pages");
        assert_eq!(count(b"%PDF-1.4"), None, "nothing countable is unknown, not one page");
    }

    #[test]
    fn counts_pages_kept_in_object_streams_and_escaped_names() {
        let objects = b"3 0 << /Type /Page >> << /Type /P#61ge >> << /Type /Page >>".to_vec();
        let compressed = zlib(&objects);
        let mut pdf = b"%PDF-1.7\n2 0 obj << /Type /Pages /Count 1 >> endobj\n".to_vec();
        pdf.extend(format!("5 0 obj << /Type /ObjStm /N 3 /First 4 /Filter /FlateDecode /Length {} >>\nstream\n", compressed.len()).as_bytes());
        pdf.extend(&compressed);
        pdf.extend(b"\nendstream\nendobj\n%%EOF\n");
        assert_eq!(count(&pdf), Some(3));
    }

    #[test]
    fn a_compressed_bomb_or_deep_nesting_is_refused_within_limits() {
        let bomb = zlib(&vec![b' '; (MAX_INFLATED_BYTES + 1024) as usize]);
        let mut pdf = b"%PDF-1.7\n5 0 obj << /Type /ObjStm /Filter /FlateDecode >>\nstream\n".to_vec();
        pdf.extend(&bomb);
        pdf.extend(b"\nendstream\nendobj\n");
        assert_eq!(count(&pdf), None);
        assert!(!within_limits(&pdf));
        let mut deep = b"%PDF-1.7\n1 0 obj ".to_vec();
        deep.extend(std::iter::repeat_n(b'[', 10_000));
        assert_eq!(count(&deep), None);
        assert!(!within_limits(&deep));
        assert!(within_limits(&plain(2, 2)));
    }
}
