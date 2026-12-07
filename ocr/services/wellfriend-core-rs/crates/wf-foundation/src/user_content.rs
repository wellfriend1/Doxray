//! Serving bytes a customer uploaded (security assessment 2026-11-10 WF-03).
//!
//! The stored MIME type of a document version comes from the uploader (the
//! request `Content-Type` on the platform API, the upload body on the web), so
//! it is never echoed on an inline response. A response may be inline only
//! when the declared type is on a short safe list AND the bytes start with
//! that type's signature; everything else is served as an
//! `application/octet-stream` attachment. Every user-bytes response carries
//! `X-Content-Type-Options: nosniff` and a sandbox CSP, so even a response a
//! browser does render cannot run script on the app origin.

use http::{HeaderMap, HeaderValue, header};

/// The CSP every user-bytes response carries.
pub const SANDBOX_CSP: &str = "default-src 'none'; sandbox";

/// The content type of a response that is not one of the safe inline types.
pub const OPAQUE_MIME: &str = "application/octet-stream";

fn essence(declared: &str) -> String {
    declared
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// The safe-list type `declared` names: PDF and raster images only (never
/// HTML, SVG, XML, scripts or text).
fn safe_type(declared: &str) -> Option<&'static str> {
    Some(match essence(declared).as_str() {
        "application/pdf" => "application/pdf",
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" | "image/pjpeg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        _ => return None,
    })
}

fn signature_matches(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "application/pdf" => bytes.starts_with(b"%PDF-"),
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// The canonical inline type for `declared` when it is on the safe list and
/// the bytes start with that type's signature.
pub fn inline_mime(declared: &str, bytes: &[u8]) -> Option<&'static str> {
    let mime = safe_type(declared)?;
    signature_matches(mime, bytes).then_some(mime)
}

/// The `(content type, disposition)` a user-bytes response uses when the
/// caller asked for `requested` ("inline" or "attachment"): anything off the
/// safe list, or whose bytes do not match, is an opaque attachment.
pub fn served_type(declared: &str, bytes: &[u8], requested: &str) -> (&'static str, &'static str) {
    match inline_mime(declared, bytes) {
        Some(mime) if requested == "inline" => (mime, "inline"),
        Some(mime) => (mime, "attachment"),
        None => (OPAQUE_MIME, "attachment"),
    }
}

/// The type a user-bytes response declares when the bytes are not at hand
/// (a stream): only a safe-list type passes, everything else is opaque.
pub fn declared_safe_mime(declared: &str) -> &'static str {
    safe_type(declared).unwrap_or(OPAQUE_MIME)
}

/// The hardening headers of every response that carries user bytes.
pub fn harden(headers: &mut HeaderMap) {
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX_CSP));
}

/// The same headers as `(name, value)` pairs, for handlers that build
/// responses from string tuples.
pub const HARDENING: [(&str, &str); 2] = [
    ("X-Content-Type-Options", "nosniff"),
    ("Content-Security-Policy", SANDBOX_CSP),
];

/// QF-5741: the `Content-Disposition` of a download whose name may be any
/// text a person typed (a Studio "Output name", a document title). The
/// RFC 6266 `filename*` carries the exact UTF-8 name, which browsers save
/// under; the quoted `filename` is its ASCII fallback (each character outside
/// printable ASCII, and `"` and `\`, becomes `_`). Path separators and
/// control characters never survive.
pub fn attachment_disposition(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .collect();
    let clean = clean.trim();
    let clean = if clean.is_empty() { "download" } else { clean };
    let fallback: String = clean
        .chars()
        .map(|c| if c.is_ascii() && !matches!(c, '"' | '\\') { c } else { '_' })
        .collect();
    let mut encoded = String::with_capacity(clean.len() * 3);
    for byte in clean.bytes() {
        // RFC 5987 attr-char: ALPHA / DIGIT / "!#$&+-.^_`|~"
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qf5741_a_typed_name_survives_the_download() {
        assert_eq!(
            attachment_disposition("Résumé final.pdf"),
            "attachment; filename=\"R_sum_ final.pdf\"; filename*=UTF-8''R%C3%A9sum%C3%A9%20final.pdf"
        );
        assert_eq!(
            attachment_disposition("report \"v2\".pdf"),
            "attachment; filename=\"report _v2_.pdf\"; filename*=UTF-8''report%20%22v2%22.pdf"
        );
        assert_eq!(
            attachment_disposition("../a\r\nb.pdf"),
            "attachment; filename=\"..ab.pdf\"; filename*=UTF-8''..ab.pdf"
        );
        assert_eq!(
            attachment_disposition("  "),
            "attachment; filename=\"download\"; filename*=UTF-8''download"
        );
    }

    #[test]
    fn active_types_are_never_inline() {
        // WF-03: an uploader-declared active type is an opaque attachment.
        for declared in [
            "text/html",
            "text/html; charset=utf-8",
            "image/svg+xml",
            "application/xhtml+xml",
            "text/xml",
            "application/xml",
            "text/plain",
            "application/javascript",
            "",
        ] {
            assert_eq!(inline_mime(declared, b"%PDF-1.7 <script>"), None, "{declared}");
            assert_eq!(served_type(declared, b"<html>", "inline"), (OPAQUE_MIME, "attachment"), "{declared}");
            assert_eq!(declared_safe_mime(declared), OPAQUE_MIME, "{declared}");
        }
    }

    #[test]
    fn a_safe_type_must_match_its_signature() {
        assert_eq!(inline_mime("application/pdf", b"<html><script>"), None);
        assert_eq!(inline_mime("image/png", b"<svg onload=x>"), None);
        assert_eq!(inline_mime("Application/PDF; x=y", b"%PDF-1.7"), Some("application/pdf"));
        assert_eq!(inline_mime("image/png", b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(inline_mime("image/jpeg", &[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(inline_mime("image/webp", b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(served_type("application/pdf", b"%PDF-1.4", "inline"), ("application/pdf", "inline"));
        assert_eq!(served_type("application/pdf", b"%PDF-1.4", "attachment"), ("application/pdf", "attachment"));
    }

    #[test]
    fn hardening_sets_nosniff_and_a_sandbox() {
        let mut headers = HeaderMap::new();
        harden(&mut headers);
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("sandbox"));
    }
}
