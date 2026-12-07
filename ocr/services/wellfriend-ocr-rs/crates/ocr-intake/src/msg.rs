//! Outlook `.msg` messages (MS-OXMSG): an OLE compound file read with the
//! pure-Rust `cfb` crate. Like an `.eml` ([`crate::eml`]), the summary
//! headers and the body become one page of text, every attachment re-enters
//! intake, and inline images under 10 KB (signature logos) are ignored. A
//! message attached to the message (attach method 5, an embedded message
//! storage) is read the same way, as its own page and attachments.
//!
//! Properties are read from their `__substg1.0_{id}{type}` streams:
//!
//! | Property | Id | Used for |
//! |---|---|---|
//! | Subject | `0037` | `Subject:` |
//! | Sender name, SMTP address | `0C1A`, `5D01` (else `0C1F`) | `From:` |
//! | Display To, Cc | `0E04`, `0E03` | `To:`, `Cc:` |
//! | Transport headers | `007D` | `Date:` (else the submit time, `0039`) |
//! | Body, HTML body | `1000`, `1013` | the body (plain text preferred) |
//! | Attachment data, long / short file name, display name | `3701`, `3707`, `3704`, `3001` | attachments |
//! | Attach method, hidden, content id | `3705`, `7FFE`, `3712` | embedded messages and inline images |
//!
//! A message holding only a compressed-RTF body (`1009`) gives its headers
//! without body text.

use std::io::{Cursor, Read};

use ocr_core::{OcrError, OcrErrorCode, OcrResult};

use crate::eml::{Attachment, MIN_INLINE_IMAGE};
use crate::text::{decode_charset, html_to_text, normalize_lines};

/// Embedded messages nest at most this deep inside one file (intake's
/// container depth then decides how many of them are read).
const MAX_EMBEDDED_DEPTH: usize = 4;
/// Attachments read from one message.
const MAX_ATTACHMENTS: usize = 500;
/// The largest property stream read (the file itself is at most 50 MB).
const MAX_STREAM_BYTES: u64 = 64 << 20;

const PROPERTIES: &str = "__properties_version1.0";
const SUBSTG: &str = "__substg1.0_";
const ATTACH: &str = "__attach_version1.0_#";

/// What intake takes from a message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MsgMessage {
    /// Summary headers, a blank line, then the body.
    pub text: String,
    pub attachments: Vec<Attachment>,
    /// Messages attached to this one (name, message).
    pub embedded: Vec<(String, MsgMessage)>,
}

type Compound<'a> = cfb::CompoundFile<Cursor<&'a [u8]>>;

/// Whether an OLE compound file is an Outlook message: a root property
/// stream next to `__substg1.0_` property streams.
pub fn is_msg(bytes: &[u8]) -> bool {
    let Ok(cf) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
        return false;
    };
    let mut properties = false;
    let mut substg = false;
    for entry in cf.read_root_storage() {
        properties |= entry.is_stream() && entry.name() == PROPERTIES;
        substg |= entry.name().starts_with(SUBSTG);
    }
    properties && substg
}

/// Whether an OLE compound file holds an encrypted OOXML package.
pub fn is_encrypted_package(bytes: &[u8]) -> Option<bool> {
    let cf = cfb::CompoundFile::open(Cursor::new(bytes)).ok()?;
    Some(cf.is_stream("/EncryptedPackage"))
}

/// Reads a message; `file_corrupt` when the compound file does not open.
pub fn read_message(bytes: &[u8]) -> OcrResult<MsgMessage> {
    let mut cf = cfb::CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("msg: {e}")))?;
    Ok(message(&mut cf, "", 0))
}

fn read_stream(cf: &mut Compound<'_>, path: &str) -> Option<Vec<u8>> {
    if !cf.is_stream(path) {
        return None;
    }
    let mut stream = cf.open_stream(path).ok()?;
    let mut out = Vec::new();
    (&mut stream)
        .take(MAX_STREAM_BYTES)
        .read_to_end(&mut out)
        .ok()?;
    Some(out)
}

/// A WHATWG label for a Windows code page (`PidTagInternetCodepage`).
fn codepage_label(codepage: u32) -> &'static str {
    match codepage {
        65001 => "utf-8",
        1250 => "windows-1250",
        1251 => "windows-1251",
        1253 => "windows-1253",
        1254 => "windows-1254",
        1255 => "windows-1255",
        1256 => "windows-1256",
        1257 => "windows-1257",
        1258 => "windows-1258",
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        20866 => "koi8-r",
        28591 => "iso-8859-1",
        28592 => "iso-8859-2",
        _ => "windows-1252",
    }
}

/// The fixed-size properties of one storage (`__properties_version1.0`):
/// tag → the first four bytes of the value.
fn fixed_properties(cf: &mut Compound<'_>, storage: &str, header: usize) -> Vec<(u32, u32, u64)> {
    let Some(data) = read_stream(cf, &format!("{storage}/{PROPERTIES}")) else {
        return Vec::new();
    };
    data.get(header..)
        .unwrap_or_default()
        .chunks_exact(16)
        .map(|entry| {
            let tag = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let low = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
            let value = u64::from_le_bytes([
                entry[8], entry[9], entry[10], entry[11], entry[12], entry[13], entry[14],
                entry[15],
            ]);
            (tag, low, value)
        })
        .collect()
}

fn fixed(props: &[(u32, u32, u64)], id: u16, kind: u16) -> Option<(u32, u64)> {
    let tag = (u32::from(id) << 16) | u32::from(kind);
    props
        .iter()
        .find(|(t, _, _)| *t == tag)
        .map(|(_, low, value)| (*low, *value))
}

struct Storage<'s> {
    path: &'s str,
    codepage: &'static str,
}

impl Storage<'_> {
    /// A string property: UTF-16 (`001F`) or 8-bit in the code page (`001E`).
    fn string(&self, cf: &mut Compound<'_>, id: u16) -> Option<String> {
        let path = |kind: &str| format!("{}/{SUBSTG}{id:04X}{kind}", self.path);
        let text = if let Some(data) = read_stream(cf, &path("001F")) {
            let units: Vec<u16> = data
                .chunks_exact(2)
                .map(|u| u16::from_le_bytes([u[0], u[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            decode_charset(&read_stream(cf, &path("001E"))?, Some(self.codepage))
        };
        let text = text.trim_end_matches('\0').trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    fn binary(&self, cf: &mut Compound<'_>, id: u16) -> Option<Vec<u8>> {
        read_stream(cf, &format!("{}/{SUBSTG}{id:04X}0102", self.path))
    }
}

/// A FILETIME (100 ns since 1601) as `YYYY-MM-DD HH:MM UTC`.
fn filetime(value: u64) -> Option<String> {
    let seconds = i64::try_from(value / 10_000_000).ok()? - 11_644_473_600;
    if seconds <= 0 {
        return None;
    }
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rest / 3600,
        rest / 60 % 60
    ))
}

/// The `Date:` header of the transport headers, unfolded.
fn header_date(headers: &str) -> Option<String> {
    let mut lines = headers.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("date")
        {
            let mut value = value.trim().to_owned();
            while let Some(next) = lines.peek()
                && next.starts_with([' ', '\t'])
            {
                value.push(' ');
                value.push_str(next.trim());
                lines.next();
            }
            return (!value.is_empty()).then_some(value);
        }
    }
    None
}

/// Reads the message rooted at `path` ("" for the file's root).
fn message(cf: &mut Compound<'_>, path: &str, depth: usize) -> MsgMessage {
    // The root's property stream has a 32-byte header, an embedded message's 24.
    let props = fixed_properties(cf, path, if depth == 0 { 32 } else { 24 });
    let codepage = fixed(&props, 0x3FDE, 0x0003)
        .or_else(|| fixed(&props, 0x3FFD, 0x0003))
        .map_or("windows-1252", |(cp, _)| codepage_label(cp));
    let s = Storage { path, codepage };
    let mut text = String::new();
    let sender_name = s.string(cf, 0x0C1A);
    let sender_address = s.string(cf, 0x5D01).or_else(|| {
        // An Exchange DN (`/O=…`) is not an address.
        s.string(cf, 0x0C1F).filter(|a| a.contains('@'))
    });
    let from = match (sender_name, sender_address) {
        (Some(name), Some(address)) if name != address => Some(format!("{name} <{address}>")),
        (Some(name), _) => Some(name),
        (None, address) => address,
    };
    let date = s
        .string(cf, 0x007D)
        .and_then(|h| header_date(&h))
        .or_else(|| fixed(&props, 0x0039, 0x0040).and_then(|(_, v)| filetime(v)));
    for (name, value) in [
        ("From", from),
        ("To", s.string(cf, 0x0E04)),
        ("Cc", s.string(cf, 0x0E03)),
        ("Date", date),
        ("Subject", s.string(cf, 0x0037)),
    ] {
        if let Some(value) = value {
            text.push_str(&format!("{name}: {value}\n"));
        }
    }
    let body = s
        .string(cf, 0x1000)
        .map(|b| normalize_lines(&b))
        .or_else(|| {
            let html = s
                .binary(cf, 0x1013)
                .map(|b| decode_charset(&b, Some(codepage)))
                .or_else(|| s.string(cf, 0x1013))?;
            Some(html_to_text(&html))
        });
    if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
        text.push('\n');
        text.push_str(body.trim_end());
    }
    let mut out = MsgMessage {
        text: text.trim_end().to_owned(),
        ..MsgMessage::default()
    };
    let storages: Vec<String> = cf
        .read_storage(if path.is_empty() { "/" } else { path })
        .map(|entries| {
            entries
                .filter(|e| e.is_storage() && e.name().starts_with(ATTACH))
                .map(|e| e.name().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut storages = storages;
    storages.sort();
    for (n, name) in storages.into_iter().take(MAX_ATTACHMENTS).enumerate() {
        let attach_path = format!("{path}/{name}");
        let a = Storage {
            path: &attach_path,
            codepage,
        };
        let props = fixed_properties(cf, &attach_path, 8);
        let method = fixed(&props, 0x3705, 0x0003).map_or(1, |(m, _)| m);
        let hidden = fixed(&props, 0x7FFE, 0x000B).is_some_and(|(v, _)| v & 0xFFFF != 0);
        let file_name = a
            .string(cf, 0x3707)
            .or_else(|| a.string(cf, 0x3704))
            .or_else(|| a.string(cf, 0x3001));
        let embedded_path = format!("{attach_path}/{SUBSTG}3701000D");
        if method == 5 || cf.is_storage(&embedded_path) {
            if depth + 1 < MAX_EMBEDDED_DEPTH && cf.is_storage(&embedded_path) {
                let inner = message(cf, &embedded_path, depth + 1);
                let name = file_name.unwrap_or_else(|| format!("message-{}.msg", n + 1));
                out.embedded.push((name, inner));
            }
            continue;
        }
        let Some(bytes) = a.binary(cf, 0x3701).filter(|b| !b.is_empty()) else {
            continue; // OLE objects and references carry no file
        };
        let inline = hidden || a.string(cf, 0x3712).is_some();
        if inline && bytes.len() < MIN_INLINE_IMAGE {
            continue;
        }
        out.attachments.push(Attachment {
            name: file_name.unwrap_or_else(|| format!("attachment-{}", n + 1)),
            bytes,
        });
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    fn put(cf: &mut cfb::CompoundFile<Cursor<Vec<u8>>>, path: &str, data: &[u8]) {
        cf.create_stream(path).unwrap().write_all(data).unwrap();
    }

    /// A property stream: `header` bytes, then one 16-byte entry per
    /// (id, type, value).
    fn properties(header: usize, entries: &[(u16, u16, u64)]) -> Vec<u8> {
        let mut out = vec![0u8; header];
        for (id, kind, value) in entries {
            out.extend(((u32::from(*id) << 16) | u32::from(*kind)).to_le_bytes());
            out.extend(6u32.to_le_bytes());
            out.extend(value.to_le_bytes());
        }
        out
    }

    /// A small Outlook message: headers, a plain body, a PDF attachment, a
    /// tiny inline logo, and an attached message with its own body.
    pub fn sample_msg(attachment: &[u8]) -> Vec<u8> {
        let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        // 2024-03-14 09:30 UTC as a FILETIME.
        let submit = (1_710_408_600u64 + 11_644_473_600) * 10_000_000;
        put(
            &mut cf,
            "/__properties_version1.0",
            &properties(32, &[(0x0039, 0x0040, submit), (0x3FDE, 0x0003, 65001)]),
        );
        put(&mut cf, "/__substg1.0_0037001F", &utf16("Invoice INV-2041"));
        put(&mut cf, "/__substg1.0_0C1A001F", &utf16("José Pérez"));
        put(&mut cf, "/__substg1.0_5D01001F", &utf16("jose@example.com"));
        put(&mut cf, "/__substg1.0_0E04001F", &utf16("Accounts"));
        put(
            &mut cf,
            "/__substg1.0_1000001F",
            &utf16("Please pay €10.\r\nThanks\0"),
        );
        // Attachment 0: a PDF by value.
        cf.create_storage("/__attach_version1.0_#00000000").unwrap();
        put(
            &mut cf,
            "/__attach_version1.0_#00000000/__properties_version1.0",
            &properties(8, &[(0x3705, 0x0003, 1)]),
        );
        put(
            &mut cf,
            "/__attach_version1.0_#00000000/__substg1.0_3707001F",
            &utf16("inv.pdf"),
        );
        put(
            &mut cf,
            "/__attach_version1.0_#00000000/__substg1.0_37010102",
            attachment,
        );
        // Attachment 1: a tiny inline image (a signature logo).
        cf.create_storage("/__attach_version1.0_#00000001").unwrap();
        put(
            &mut cf,
            "/__attach_version1.0_#00000001/__properties_version1.0",
            &properties(8, &[(0x3705, 0x0003, 1)]),
        );
        put(
            &mut cf,
            "/__attach_version1.0_#00000001/__substg1.0_3712001F",
            &utf16("logo@cid"),
        );
        put(
            &mut cf,
            "/__attach_version1.0_#00000001/__substg1.0_37010102",
            b"\x89PNG\r\n\x1a\n",
        );
        // Attachment 2: an attached message (8-bit strings in windows-1252).
        let inner = "/__attach_version1.0_#00000002/__substg1.0_3701000D";
        cf.create_storage("/__attach_version1.0_#00000002").unwrap();
        put(
            &mut cf,
            "/__attach_version1.0_#00000002/__properties_version1.0",
            &properties(8, &[(0x3705, 0x0003, 5)]),
        );
        put(
            &mut cf,
            "/__attach_version1.0_#00000002/__substg1.0_3001001F",
            &utf16("Earlier note"),
        );
        cf.create_storage(inner).unwrap();
        put(
            &mut cf,
            &format!("{inner}/__properties_version1.0"),
            &properties(24, &[]),
        );
        put(
            &mut cf,
            &format!("{inner}/__substg1.0_0037001E"),
            b"Caf\xe9 order",
        );
        put(
            &mut cf,
            &format!("{inner}/__substg1.0_007D001F"),
            &utf16("Received: x\r\nDate: Wed, 13 Mar 2024\r\n 08:00:00 +0000\r\nSubject: y\r\n"),
        );
        put(
            &mut cf,
            &format!("{inner}/__substg1.0_10130102"),
            b"<p>Two <b>bags</b></p>",
        );
        cf.flush().unwrap();
        cf.into_inner().into_inner()
    }

    #[test]
    fn a_message_gives_headers_body_attachments_and_attached_messages() {
        let bytes = sample_msg(b"%PDF-1.7\n");
        assert!(is_msg(&bytes));
        assert_eq!(is_encrypted_package(&bytes), Some(false));
        let m = read_message(&bytes).unwrap();
        assert_eq!(
            m.text,
            "From: José Pérez <jose@example.com>\nTo: Accounts\nDate: 2024-03-14 09:30 UTC\nSubject: Invoice INV-2041\n\nPlease pay €10.\nThanks"
        );
        assert_eq!(m.attachments.len(), 1, "the tiny inline logo is ignored");
        assert_eq!(m.attachments[0].name, "inv.pdf");
        assert_eq!(m.attachments[0].bytes, b"%PDF-1.7\n");
        assert_eq!(m.embedded.len(), 1);
        let (name, inner) = &m.embedded[0];
        assert_eq!(name, "Earlier note");
        assert_eq!(
            inner.text,
            "Date: Wed, 13 Mar 2024 08:00:00 +0000\nSubject: Café order\n\nTwo bags"
        );
    }

    #[test]
    fn other_compound_files_are_not_messages() {
        let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        put(&mut cf, "/WordDocument", b"x");
        cf.flush().unwrap();
        let doc = cf.into_inner().into_inner();
        assert!(!is_msg(&doc));
        assert_eq!(is_encrypted_package(&doc), Some(false));
        assert!(!is_msg(b"not a compound file"));
        assert!(read_message(b"nope").is_err());
        assert_eq!(filetime(0), None);
        assert_eq!(
            header_date("From: a\r\nDATE:  Thu, 1 Feb 2024 10:00 +0100\r\n"),
            Some("Thu, 1 Feb 2024 10:00 +0100".into())
        );
    }
}
