//! `Request.formData()` as Node's undici implements it: the Fetch "extract a
//! MIME type" step, the WHATWG MIME type parser, and undici's
//! `multipartFormDataParser` as of undici 7.29 (Node 24, which production
//! runs): a preamble before the first boundary and an epilogue after the
//! closing one are ignored, every line break must be CR LF, and
//! Content-Disposition is parsed as a disposition type plus attributes
//! (case-insensitive `form-data`, any attribute order, RFC 5987 `filename*`
//! with `utf-8''`, which wins over `filename`). The probes behind each rule
//! live in `scripts/core-rs/documents-parity.mjs` (`multipart`).

use crate::envelope::node_base64_decode;

/// One `FormData` entry value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormValue {
    Text(String),
    File {
        name: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEntry {
    pub name: String,
    pub value: FormValue,
}

/// Why `formData()` rejected: every variant renders as `BAD_REQUEST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormDataError;

fn is_http_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | b' ')
}

fn is_token(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn is_quoted_string_token(c: char) -> bool {
    c == '\t' || (' '..='~').contains(&c) || ('\u{80}'..='\u{ff}').contains(&c)
}

/// A parsed MIME type: lower-cased essence and parameters in first-wins order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeType {
    pub essence: String,
    pub parameters: Vec<(String, String)>,
}

impl MimeType {
    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// WHATWG "parse a MIME type" over a string of code points.
pub fn parse_mime_type(input: &str) -> Option<MimeType> {
    let chars: Vec<char> = input.chars().collect();
    let mut start = 0;
    let mut end = chars.len();
    while start < end && chars[start].is_ascii() && is_http_whitespace(chars[start] as u8) {
        start += 1;
    }
    while end > start && chars[end - 1].is_ascii() && is_http_whitespace(chars[end - 1] as u8) {
        end -= 1;
    }
    let chars = &chars[start..end];
    let mut position = 0;
    let type_start = position;
    while position < chars.len() && chars[position] != '/' {
        position += 1;
    }
    let kind: String = chars[type_start..position].iter().collect();
    if kind.is_empty() || !kind.chars().all(is_token) || position >= chars.len() {
        return None;
    }
    position += 1;
    let subtype_start = position;
    while position < chars.len() && chars[position] != ';' {
        position += 1;
    }
    let mut subtype: String = chars[subtype_start..position].iter().collect();
    while subtype.ends_with(|c: char| c.is_ascii() && is_http_whitespace(c as u8)) {
        subtype.pop();
    }
    if subtype.is_empty() || !subtype.chars().all(is_token) {
        return None;
    }
    let mut mime = MimeType {
        essence: format!(
            "{}/{}",
            kind.to_ascii_lowercase(),
            subtype.to_ascii_lowercase()
        ),
        parameters: Vec::new(),
    };
    while position < chars.len() {
        position += 1;
        while position < chars.len()
            && chars[position].is_ascii()
            && is_http_whitespace(chars[position] as u8)
        {
            position += 1;
        }
        let name_start = position;
        while position < chars.len() && chars[position] != ';' && chars[position] != '=' {
            position += 1;
        }
        let name: String = chars[name_start..position]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        if position < chars.len() {
            if chars[position] == ';' {
                continue;
            }
            position += 1;
        }
        if position >= chars.len() {
            break;
        }
        let value: String;
        if chars[position] == '"' {
            // "collect an HTTP quoted string" with the extract-value flag.
            position += 1;
            let mut collected = String::new();
            loop {
                while position < chars.len() && chars[position] != '"' && chars[position] != '\\' {
                    collected.push(chars[position]);
                    position += 1;
                }
                if position >= chars.len() {
                    break;
                }
                let quote_or_backslash = chars[position];
                position += 1;
                if quote_or_backslash == '\\' {
                    if position >= chars.len() {
                        collected.push('\\');
                        break;
                    }
                    collected.push(chars[position]);
                    position += 1;
                } else {
                    break;
                }
            }
            value = collected;
            while position < chars.len() && chars[position] != ';' {
                position += 1;
            }
        } else {
            let value_start = position;
            while position < chars.len() && chars[position] != ';' {
                position += 1;
            }
            let mut collected: String = chars[value_start..position].iter().collect();
            while collected.ends_with(|c: char| c.is_ascii() && is_http_whitespace(c as u8)) {
                collected.pop();
            }
            if collected.is_empty() {
                continue;
            }
            value = collected;
        }
        if !name.is_empty()
            && name.chars().all(is_token)
            && value.chars().all(is_quoted_string_token)
            && mime.parameter(&name).is_none()
        {
            mime.parameters.push((name, value));
        }
    }
    Some(mime)
}

/// Fetch "getting, decoding, and splitting" a header value.
fn split_header_values(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut position = 0;
    let mut values = Vec::new();
    let mut temporary = String::new();
    while position < chars.len() {
        while position < chars.len() && chars[position] != '"' && chars[position] != ',' {
            temporary.push(chars[position]);
            position += 1;
        }
        if position < chars.len() {
            if chars[position] == '"' {
                // Collect an HTTP quoted string without extracting it.
                let start = position;
                position += 1;
                loop {
                    while position < chars.len()
                        && chars[position] != '"'
                        && chars[position] != '\\'
                    {
                        position += 1;
                    }
                    if position >= chars.len() {
                        break;
                    }
                    let current = chars[position];
                    position += 1;
                    if current == '\\' {
                        if position >= chars.len() {
                            break;
                        }
                        position += 1;
                    } else {
                        break;
                    }
                }
                temporary.extend(&chars[start..position]);
                if position < chars.len() {
                    continue;
                }
            } else {
                position += 1;
            }
        }
        values.push(temporary.trim_matches(|c| c == '\t' || c == ' ').to_owned());
        temporary.clear();
    }
    if values.is_empty() && chars.is_empty() {
        values.push(String::new());
    }
    values
}

/// Fetch "extract a MIME type" over the request's `Content-Type`.
pub fn extract_mime_type(content_type: Option<&str>) -> Option<MimeType> {
    let content_type = content_type?;
    let mut mime: Option<MimeType> = None;
    let mut charset: Option<String> = None;
    let mut essence: Option<String> = None;
    for value in split_header_values(content_type) {
        let Some(mut temporary) = parse_mime_type(&value) else {
            continue;
        };
        if temporary.essence == "*/*" {
            continue;
        }
        if essence.as_deref() != Some(temporary.essence.as_str()) {
            charset = temporary.parameter("charset").map(str::to_owned);
            essence = Some(temporary.essence.clone());
        } else if temporary.parameter("charset").is_none()
            && let Some(charset) = &charset
        {
            temporary
                .parameters
                .push(("charset".into(), charset.clone()));
        }
        mime = Some(temporary);
    }
    mime
}

fn starts_with(input: &[u8], prefix: &[u8], position: usize) -> bool {
    input.len() >= position + prefix.len() && &input[position..position + prefix.len()] == prefix
}

fn collect(input: &[u8], position: &mut usize, keep: impl Fn(u8) -> bool) -> Vec<u8> {
    let start = *position;
    while *position < input.len() && keep(input[*position]) {
        *position += 1;
    }
    input[start..*position].to_vec()
}

fn byte_at(input: &[u8], index: usize) -> Option<u8> {
    input.get(index).copied()
}

/// `new TextDecoder().decode(bytes)`: lossy UTF-8 with a leading BOM removed.
fn text_decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn replace_ci(value: &str, needle: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(index) = rest.to_ascii_lowercase().find(&needle.to_ascii_lowercase()) {
        out.push_str(&rest[..index]);
        out.push_str(replacement);
        rest = &rest[index + needle.len()..];
    }
    out.push_str(rest);
    out
}

/// undici's `isToken`: US-ASCII, not a space, CTL or tspecial.
fn is_token_byte(c: u8) -> bool {
    c < 0x7f && c > 0x1f && c != b' ' && !b"()<>@,;:\\\"/[]?=".contains(&c)
}

/// `decodeURIComponent`: `%XX` escapes decode to UTF-8; a malformed escape or
/// an escaped sequence that is not UTF-8 throws.
fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            let next = value[index..].chars().next()?;
            out.push(next);
            index += next.len_utf8();
            continue;
        }
        let mut run = Vec::new();
        while index < bytes.len() && bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            run.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        }
        out.push_str(std::str::from_utf8(&run).ok()?);
    }
    Some(out)
}

struct Attribute {
    name: String,
    value: String,
    extended: bool,
}

/// `parseContentDispositionAttribute(input, position)`: `Ok(None)` ends the
/// attribute list (undici returns null), `Err` rejects the whole body.
fn parse_attribute(input: &[u8], position: &mut usize) -> Result<Option<Attribute>, FormDataError> {
    if byte_at(input, *position) == Some(b';') {
        *position += 1;
    }
    collect(input, position, |c| c == b' ' || c == b'\t');
    let attribute_name = collect(input, position, |c| {
        is_token_byte(c) && c != b'=' && c != b'*'
    });
    if attribute_name.is_empty() {
        return Ok(None);
    }
    let name = latin1(&attribute_name).to_ascii_lowercase();
    let extended = byte_at(input, *position) == Some(b'*');
    if extended {
        *position += 1;
    }
    if byte_at(input, *position) != Some(b'=') {
        return Ok(None);
    }
    *position += 1;
    collect(input, position, |c| c == b' ' || c == b'\t');
    let value = if extended {
        let raw = collect(input, position, |c| {
            c != b' ' && c != b'\r' && c != b'\n' && c != b';'
        });
        let utf8 = raw.len() >= 5
            && raw[0].eq_ignore_ascii_case(&b'u')
            && raw[1].eq_ignore_ascii_case(&b't')
            && raw[2].eq_ignore_ascii_case(&b'f')
            && raw[3] == b'-'
            && raw[4] == b'8';
        if !utf8 {
            return Err(FormDataError);
        }
        decode_uri_component(&text_decode(raw.get(7..).unwrap_or(&[]))).ok_or(FormDataError)?
    } else if byte_at(input, *position) == Some(b'"') {
        *position += 1;
        let quoted = collect(input, position, |c| c != b'\n' && c != b'\r' && c != b'"');
        if byte_at(input, *position) != Some(b'"') {
            return Err(FormDataError);
        }
        *position += 1;
        let decoded = text_decode(&quoted);
        let decoded = replace_ci(&decoded, "%0A", "\n");
        let decoded = replace_ci(&decoded, "%0D", "\r");
        decoded.replace("%22", "\"")
    } else {
        text_decode(&collect(input, position, |c| is_token_byte(c) && c != b';'))
    };
    Ok(Some(Attribute {
        name,
        value,
        extended,
    }))
}

struct PartHeaders {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    encoding: Option<String>,
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

fn trim_trailing_space_tab(mut bytes: Vec<u8>) -> Vec<u8> {
    while bytes.last().is_some_and(|b| *b == b' ' || *b == b'\t') {
        bytes.pop();
    }
    bytes
}

/// `parseMultipartFormDataHeaders(input, position)`.
fn parse_headers(input: &[u8], position: &mut usize) -> Result<PartHeaders, FormDataError> {
    let mut name: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut encoding: Option<String> = None;
    loop {
        if byte_at(input, *position) == Some(b'\r') && byte_at(input, *position + 1) == Some(b'\n')
        {
            let Some(name) = name else {
                return Err(FormDataError);
            };
            return Ok(PartHeaders {
                name,
                filename,
                content_type,
                encoding,
            });
        }
        let header_name = collect(input, position, |c| c != b'\n' && c != b'\r' && c != b':');
        let start = header_name
            .iter()
            .position(|b| *b != b' ' && *b != b'\t')
            .unwrap_or(header_name.len());
        let header_name = trim_trailing_space_tab(header_name[start..].to_vec());
        let header_text = latin1(&header_name);
        if header_text.is_empty() || !header_text.chars().all(is_token) {
            return Err(FormDataError);
        }
        if byte_at(input, *position) != Some(b':') {
            return Err(FormDataError);
        }
        *position += 1;
        collect(input, position, |c| c == b' ' || c == b'\t');
        match header_text.to_ascii_lowercase().as_str() {
            "content-disposition" => {
                name = None;
                filename = None;
                // A legacy `filename` never overrides an RFC 5987 `filename*`.
                let mut filename_is_extended = false;
                let disposition = collect(input, position, is_token_byte);
                if !latin1(&disposition).eq_ignore_ascii_case("form-data") {
                    return Err(FormDataError);
                }
                while *position < input.len()
                    && (byte_at(input, *position) != Some(b'\r')
                        || byte_at(input, *position + 1) != Some(b'\n'))
                {
                    let Some(attribute) = parse_attribute(input, position)? else {
                        break;
                    };
                    if attribute.name == "name" {
                        name = Some(attribute.value);
                    } else if attribute.name == "filename" {
                        if attribute.extended {
                            filename = Some(attribute.value);
                            filename_is_extended = true;
                        } else if !filename_is_extended {
                            filename = Some(attribute.value);
                        }
                    }
                }
                if name.is_none() {
                    return Err(FormDataError);
                }
            }
            "content-type" => {
                let value = collect(input, position, |c| c != b'\n' && c != b'\r');
                content_type = Some(latin1(&trim_trailing_space_tab(value)));
            }
            "content-transfer-encoding" => {
                let value = collect(input, position, |c| c != b'\n' && c != b'\r');
                encoding = Some(latin1(&trim_trailing_space_tab(value)));
            }
            _ => {
                collect(input, position, |c| c != b'\n' && c != b'\r');
            }
        }
        if byte_at(input, *position) != Some(b'\r') || byte_at(input, *position + 1) != Some(b'\n')
        {
            return Err(FormDataError);
        }
        *position += 2;
    }
}

/// Linear-time search (WF-52, QF-4556): a window-by-window comparison costs
/// body x boundary on a hostile body.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    if from >= haystack.len() {
        return None;
    }
    memchr::memmem::find(&haystack[from..], needle).map(|index| index + from)
}

/// RFC 2046 section 5.1.1: a boundary is 1 to 70 characters.
pub const MAX_BOUNDARY_LENGTH: usize = 70;
/// The most parts one form may carry (WF-05, WF-52, QF-4555): every product
/// form has a handful of fields and at most a few dozen files.
pub const MAX_FORM_PARTS: usize = 1_000;

/// `new File([body], filename, { type })` type normalisation.
fn file_type(content_type: Option<String>) -> String {
    let value = content_type.unwrap_or_else(|| "text/plain".into());
    if !value.is_ascii() || value.chars().any(|c| !(' '..='~').contains(&c)) {
        return String::new();
    }
    value.to_ascii_lowercase()
}

/// A part's body: where it lies in the input, or its decoded bytes
/// (`Content-Transfer-Encoding: base64`).
enum PartBody {
    Range(std::ops::Range<usize>),
    Decoded(Vec<u8>),
}

/// `multipartFormDataParser(input, mimeType)`, handing each part's headers
/// and body to `entry` in order (the body is not copied here).
fn parse_parts<T>(
    input: &[u8],
    mime: &MimeType,
    mut entry: impl FnMut(PartHeaders, PartBody) -> T,
) -> Result<Vec<T>, FormDataError> {
    let boundary_string = mime.parameter("boundary").ok_or(FormDataError)?;
    if boundary_string.is_empty() || boundary_string.len() > MAX_BOUNDARY_LENGTH {
        return Err(FormDataError);
    }
    let boundary: Vec<u8> = [b"--".as_slice(), boundary_string.as_bytes()].concat();
    let mut entries = Vec::new();
    // RFC 2046 section 5.1.1: anything before the first boundary is a preamble.
    let mut position = find(input, &boundary, 0).ok_or(FormDataError)?;
    loop {
        if starts_with(input, &boundary, position) {
            position += boundary.len();
        } else {
            return Err(FormDataError);
        }
        // The closing delimiter ends the body; any epilogue is ignored.
        if starts_with(input, b"--", position) {
            return Ok(entries);
        }
        if byte_at(input, position) != Some(b'\r') || byte_at(input, position + 1) != Some(b'\n') {
            return Err(FormDataError);
        }
        position += 2;
        let headers = parse_headers(input, &mut position)?;
        position += 2;
        let boundary_index = find(input, &boundary[2..], position).ok_or(FormDataError)?;
        let end = boundary_index.saturating_sub(4).max(position);
        let range = position.min(input.len())..end.min(input.len());
        position += range.len();
        let body = if headers.encoding.as_deref() == Some("base64") {
            PartBody::Decoded(node_base64_decode(&String::from_utf8_lossy(&input[range])))
        } else {
            PartBody::Range(range)
        };
        if byte_at(input, position) != Some(b'\r') || byte_at(input, position + 1) != Some(b'\n') {
            return Err(FormDataError);
        }
        position += 2;
        if entries.len() >= MAX_FORM_PARTS {
            return Err(FormDataError);
        }
        entries.push(entry(headers, body));
    }
}

/// `multipartFormDataParser(input, mimeType)`.
pub fn parse_multipart(input: &[u8], mime: &MimeType) -> Result<Vec<FormEntry>, FormDataError> {
    parse_parts(input, mime, |headers, body| {
        let body = match body {
            PartBody::Range(range) => input[range].to_vec(),
            PartBody::Decoded(bytes) => bytes,
        };
        FormEntry {
            value: match headers.filename {
                Some(name) => FormValue::File {
                    name,
                    content_type: file_type(headers.content_type),
                    bytes: body,
                },
                // UTF-8 decoding with ignoreBOM: a leading BOM stays in the value.
                None => FormValue::Text(String::from_utf8_lossy(&body).into_owned()),
            },
            name: headers.name,
        }
    })
}

/// One [`parse_multipart_shared`] entry value: a file's bytes share the
/// request body's buffer instead of being copied out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedFormValue {
    Text(String),
    File {
        name: String,
        content_type: String,
        bytes: bytes::Bytes,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFormEntry {
    pub name: String,
    pub value: SharedFormValue,
}

/// [`parse_multipart`] over a body already held as [`bytes::Bytes`]: the
/// same entries, but a file's bytes are a slice of `input` (no copy), so a
/// large upload is held once, not twice. A base64 part is decoded into its
/// own buffer, as before.
pub fn parse_multipart_shared(
    input: &bytes::Bytes,
    mime: &MimeType,
) -> Result<Vec<SharedFormEntry>, FormDataError> {
    parse_parts(input, mime, |headers, body| {
        let value = match headers.filename {
            Some(name) => SharedFormValue::File {
                name,
                content_type: file_type(headers.content_type),
                bytes: match body {
                    PartBody::Range(range) => input.slice(range),
                    PartBody::Decoded(bytes) => bytes::Bytes::from(bytes),
                },
            },
            None => SharedFormValue::Text(match body {
                PartBody::Range(range) => String::from_utf8_lossy(&input[range]).into_owned(),
                PartBody::Decoded(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            }),
        };
        SharedFormEntry {
            name: headers.name,
            value,
        }
    })
}

/// `(await request.formData()).get(name)` for a multipart or URL-encoded
/// body: `Ok(None)` where the entry is missing.
pub fn form_data_get(
    content_type: Option<&str>,
    body: &[u8],
    name: &str,
) -> Result<Option<FormValue>, FormDataError> {
    let mime = extract_mime_type(content_type).ok_or(FormDataError)?;
    match mime.essence.as_str() {
        "multipart/form-data" => Ok(parse_multipart(body, &mime)?
            .into_iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.value)),
        "application/x-www-form-urlencoded" => Ok(url::form_urlencoded::parse(body)
            .find(|(key, _)| key == name)
            .map(|(_, value)| FormValue::Text(value.into_owned()))),
        _ => Err(FormDataError),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hostile_boundaries_and_part_counts_are_refused_in_linear_time() {
        // WF-52 (QF-4556): an over-long boundary is refused, and a body that
        // nearly matches a long boundary everywhere is searched linearly.
        let long = "a".repeat(71);
        let mime = super::extract_mime_type(Some(&format!("multipart/form-data; boundary={long}"))).unwrap();
        assert!(super::parse_multipart(b"--x", &mime).is_err());
        let near = format!("{}b", "a".repeat(69));
        let mime = super::extract_mime_type(Some(&format!("multipart/form-data; boundary={near}"))).unwrap();
        let body = vec![b'a'; 8 * 1024 * 1024];
        let started = std::time::Instant::now();
        assert!(super::parse_multipart(&body, &mime).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        // WF-05 (QF-4555): the number of parts is bounded.
        let mime = super::extract_mime_type(Some("multipart/form-data; boundary=X")).unwrap();
        let mut many = String::new();
        for i in 0..(super::MAX_FORM_PARTS + 1) {
            many.push_str(&format!("--X\r\nContent-Disposition: form-data; name=\"k{i}\"\r\n\r\nv\r\n"));
        }
        many.push_str("--X--\r\n");
        assert!(super::parse_multipart(many.as_bytes(), &mime).is_err());
        let few = "--X\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\nv\r\n--X--\r\n";
        assert_eq!(super::parse_multipart(few.as_bytes(), &mime).unwrap().len(), 1);
    }

    use super::*;

    const DEF: &str = "multipart/form-data; boundary=b";

    fn get(body: &str, content_type: &str) -> Result<Option<FormValue>, FormDataError> {
        let plain = form_data_get(Some(content_type), body.as_bytes(), "image");
        // The zero-copy parser answers every case exactly as the copying one.
        if let Some(mime) = extract_mime_type(Some(content_type))
            .filter(|mime| mime.essence == "multipart/form-data")
        {
            let input = bytes::Bytes::copy_from_slice(body.as_bytes());
            let shared = parse_multipart_shared(&input, &mime).map(|entries| {
                entries
                    .into_iter()
                    .find(|entry| entry.name == "image")
                    .map(|entry| match entry.value {
                        SharedFormValue::Text(text) => FormValue::Text(text),
                        SharedFormValue::File {
                            name,
                            content_type,
                            bytes,
                        } => FormValue::File {
                            name,
                            content_type,
                            bytes: bytes.to_vec(),
                        },
                    })
            });
            assert_eq!(shared, plain, "{body:?}");
        }
        plain
    }

    #[test]
    fn the_shared_parser_hands_out_the_file_without_copying_it() {
        let body = bytes::Bytes::from(
            "--zz9\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{}\r\n--zz9\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.pdf\"\r\nContent-Type: application/pdf\r\n\r\n%PDF-1.7 body\r\n--zz9\r\nContent-Disposition: form-data; name=\"b64\"; filename=\"b.txt\"\r\nContent-Transfer-Encoding: base64\r\n\r\nQUJD\r\n--zz9--\r\n",
        );
        let mime = extract_mime_type(Some("multipart/form-data; boundary=zz9")).unwrap();
        let entries = parse_multipart_shared(&body, &mime).unwrap();
        assert_eq!(entries[0].value, SharedFormValue::Text("{}".into()));
        let SharedFormValue::File {
            bytes,
            content_type,
            ..
        } = &entries[1].value
        else {
            panic!("{entries:?}");
        };
        assert_eq!(
            (&bytes[..], content_type.as_str()),
            (&b"%PDF-1.7 body"[..], "application/pdf")
        );
        let inside = body.as_ptr_range();
        assert!(
            inside.contains(&bytes.as_ptr()),
            "the file is a slice of the body, not a copy"
        );
        let SharedFormValue::File { bytes, .. } = &entries[2].value else {
            panic!("{entries:?}");
        };
        assert_eq!(&bytes[..], b"ABC", "a base64 part is decoded");
    }

    fn file(
        name: &str,
        content_type: &str,
        bytes: &str,
    ) -> Result<Option<FormValue>, FormDataError> {
        Ok(Some(FormValue::File {
            name: name.into(),
            content_type: content_type.into(),
            bytes: bytes.as_bytes().to_vec(),
        }))
    }

    // Each expectation is the undici 7.29 result of the same request (Node 24.20,
    // the production runtime), probed with `Request.formData()`.
    #[test]
    fn matches_undici_form_data() {
        let part = |headers: &str| {
            format!(
                "--b\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"{headers}\r\n\r\nABC\r\n--b--"
            )
        };
        assert_eq!(
            get(&format!("{}\r\n", part("")), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("\r\nContent-Type: IMAGE/PNG; x=1"), DEF),
            file("a.png", "image/png; x=1", "ABC")
        );
        assert_eq!(
            get(&part("\r\nContent-Type:  "), DEF),
            file("a.png", "", "ABC")
        );
        assert_eq!(
            get(&part("\r\nContent-Type: image/png\u{e9}"), DEF),
            file("a.png", "", "ABC")
        );
        assert_eq!(
            get(&part("\r\nContent-Type:\timage/png\t "), DEF),
            file("a.png", "image/png", "ABC")
        );
        assert_eq!(
            get(&part("\r\nContent-Type: image/\u{1}png"), DEF),
            file("a.png", "", "ABC")
        );
        assert_eq!(
            get(&format!("\r\n\r\n{}\r\n\r\n", part("")), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("a.png", ""), DEF),
            file("", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("a.png", "a%22b.png"), DEF),
            file("a\"b.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("; filename=\"a.png\"", ""), DEF),
            Ok(Some(FormValue::Text("ABC".into())))
        );
        assert_eq!(
            get(&part("").replace("a.png", "a\\\"b.png"), DEF),
            Err(FormDataError)
        );
        // `filename*` needs the RFC 5987 `utf-8''` prefix.
        assert_eq!(
            get(&part("").replace("filename=", "filename*="), DEF),
            Err(FormDataError)
        );
        assert_eq!(
            get(
                &part("").replace("filename=\"a.png\"", "filename*=utf-8''%C3%A9.png"),
                DEF
            ),
            file("\u{e9}.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(
                &part("").replace("filename=\"a.png\"", "filename*=utf-8''%E9.png"),
                DEF
            ),
            Err(FormDataError)
        );
        // The extended form wins over the legacy one in either order.
        assert_eq!(
            get(
                &part("").replace(
                    "filename=\"a.png\"",
                    "filename*=UTF-8''b.png; filename=\"a.png\""
                ),
                DEF
            ),
            file("b.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("form-data", "Form-Data"), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("; size=3"), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("; name=", " ;  name = "), DEF),
            Err(FormDataError)
        );
        // RFC 2046: the preamble and the epilogue are ignored.
        assert_eq!(
            get(&format!("junk\r\n{}", part("")), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&format!("{}garbage", part("")), DEF),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part("").replace("\r\n", "\n"), DEF),
            Err(FormDataError)
        );
        // Every header line must end in CR LF.
        assert_eq!(get(&part("\rX"), DEF), Err(FormDataError));
        let lf_only = "--b\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"X\n\r\nABC\r\n--b--";
        assert_eq!(get(lf_only, DEF), Err(FormDataError));
        // A text value keeps a leading BOM (UTF-8 decoding with ignoreBOM).
        assert_eq!(
            get(
                &part("")
                    .replace("; filename=\"a.png\"", "")
                    .replace("ABC", "\u{feff}hi"),
                DEF
            ),
            Ok(Some(FormValue::Text("\u{feff}hi".into())))
        );
        assert_eq!(
            get(
                &part("\r\nContent-Transfer-Encoding: base64").replace("ABC", "Q!U@JD"),
                DEF
            ),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(
                &part("\r\nContent-Transfer-Encoding: BASE64").replace("ABC", "QUJD"),
                DEF
            ),
            file("a.png", "text/plain", "QUJD")
        );
        assert_eq!(
            get(&part("").replace("ABC", "xxxxb"), DEF),
            Err(FormDataError)
        );
        assert_eq!(
            get(&part("").replace("ABC", "abc"), DEF),
            Err(FormDataError)
        );
        assert_eq!(get("--b--", DEF), Ok(None));
        assert_eq!(get("", DEF), Err(FormDataError));
        let strings_first = "--b\r\nContent-Disposition: form-data; name=\"image\"\r\n\r\n1\r\n--b\r\nContent-Disposition: form-data; name=\"image\"; filename=\"z.png\"\r\n\r\nQQ\r\n--b--";
        assert_eq!(
            get(strings_first, DEF),
            Ok(Some(FormValue::Text("1".into())))
        );
        assert_eq!(
            get(&part("").replace("name=\"image\"", "name=\"im%61ge\""), DEF),
            Ok(None)
        );
        assert_eq!(
            get(&part(""), "multipart/form-data; boundary="),
            Err(FormDataError)
        );
        assert_eq!(
            get(&part(""), "multipart/form-data;boundary=b;boundary=c"),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part(""), "Multipart/Form-Data; BOUNDARY=b"),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part(""), "multipart/form-data ; boundary=b"),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part(""), "multipart/form-data; boundary=\"b\"x"),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            get(&part(""), "multipart/form-data, boundary=b"),
            Err(FormDataError)
        );
        assert_eq!(
            get(&part(""), "multipart/form-data;  boundary = b"),
            Err(FormDataError)
        );
        assert_eq!(
            get(&part(""), " multipart/form-data; boundary=b"),
            file("a.png", "text/plain", "ABC")
        );
        assert_eq!(
            form_data_get(None, part("").as_bytes(), "image"),
            Err(FormDataError)
        );
        assert_eq!(
            get("image=abc", "application/x-www-form-urlencoded"),
            Ok(Some(FormValue::Text("abc".into())))
        );
        assert_eq!(get("", "text/plain"), Err(FormDataError));
    }
}
