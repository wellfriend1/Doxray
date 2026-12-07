//! File types from bytes, never from names (architecture §5.2 rule 1).

use std::io::Cursor;

pub use ocr_core::file_types::{count_delims, sniff_delimiter};
use ocr_core::file_types::{csv_delimiter, looks_like_email};
use ocr_raster::{ImageFormat, sniff_image};

/// What a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Image(ImageFormat),
    Docx,
    Pptx,
    Xlsx,
    Zip,
    Csv {
        delimiter: u8,
    },
    Eml,
    /// Outlook message: an OLE compound file with MSG property streams.
    Msg,
    /// OLE compound file holding an encrypted Office (OOXML) package.
    EncryptedOffice,
    /// Legacy OLE compound documents: .doc, .xls and .ppt. Not supported
    /// yet (`unsupported_file_type`).
    LegacyOffice,
    /// HEIC/HEIF photos. Not supported yet (`unsupported_file_type`).
    Heic,
}

impl FileKind {
    /// The upload type (`ocr_core::file_types::UPLOAD_TYPES`) a file of this
    /// kind is, or `None` when intake does not read it. Every kind is named
    /// here, so a new one must say whether it is an upload.
    pub fn upload_kind(self) -> Option<&'static str> {
        Some(match self {
            FileKind::Pdf => "pdf",
            FileKind::Image(format) => match format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpeg",
                ImageFormat::Tiff => "tiff",
                ImageFormat::WebP => "webp",
                ImageFormat::Gif => "gif",
                ImageFormat::Bmp => "bmp",
                ImageFormat::Avif => "avif",
            },
            FileKind::Docx => "docx",
            FileKind::Pptx => "pptx",
            FileKind::Xlsx => "xlsx",
            FileKind::Zip => "zip",
            FileKind::Csv { .. } => "csv",
            FileKind::Eml => "eml",
            FileKind::Msg => "msg",
            FileKind::EncryptedOffice | FileKind::LegacyOffice | FileKind::Heic => return None,
        })
    }
}

const OLE_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

fn office_kind(bytes: &[u8]) -> Option<FileKind> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut ct = zip.by_name("[Content_Types].xml").ok()?;
    if ct.size() > 4 << 20 {
        return None;
    }
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut ct, &mut xml).ok()?;
    let has = |s: &str| xml.contains(s);
    if has("wordprocessingml.document.main")
        || has("wordprocessingml.template.main")
        || has("ms-word.document.macroEnabled.main")
        || has("ms-word.template.macroEnabledTemplate.main")
    {
        Some(FileKind::Docx)
    } else if has("presentationml.presentation.main")
        || has("presentationml.slideshow.main")
        || has("ms-powerpoint.presentation.macroEnabled.main")
        || has("ms-powerpoint.slideshow.macroEnabled.main")
    {
        Some(FileKind::Pptx)
    } else if has("spreadsheetml.sheet.main")
        || has("spreadsheetml.template.main")
        || has("ms-excel.sheet.macroEnabled.main")
    {
        Some(FileKind::Xlsx)
    } else {
        None
    }
}

/// The file's type from its bytes.
pub fn sniff(bytes: &[u8]) -> Option<FileKind> {
    if bytes.is_empty() {
        return None;
    }
    if bytes.starts_with(b"%PDF-") {
        return Some(FileKind::Pdf);
    }
    // A PDF header may follow up to 1 KB of junk, but a file that starts
    // with another format's magic is that format: an image or archive whose
    // first kilobyte merely contains `%PDF-` (metadata, an entry name) is
    // not a PDF.
    let strong_magic = sniff_image(bytes).is_some()
        || bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(OLE_MAGIC);
    if !strong_magic
        && bytes[..bytes.len().min(1024)]
            .windows(5)
            .any(|w| w == b"%PDF-")
    {
        return Some(FileKind::Pdf);
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(
            &bytes[8..12],
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
        )
    {
        return Some(FileKind::Heic);
    }
    if let Some(f) = sniff_image(bytes) {
        return Some(FileKind::Image(f));
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Some(office_kind(bytes).unwrap_or(FileKind::Zip));
    }
    if bytes.starts_with(OLE_MAGIC) {
        // The compound file's own root decides; a message may carry an
        // encrypted document as an attachment.
        if crate::msg::is_msg(bytes) {
            return Some(FileKind::Msg);
        }
        let encrypted = crate::msg::is_encrypted_package(bytes).unwrap_or_else(|| {
            // Unreadable compound file: look for the stream name itself.
            let marker: Vec<u8> = "EncryptedPackage"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            bytes.windows(marker.len()).any(|w| w == marker.as_slice())
        });
        return Some(if encrypted {
            FileKind::EncryptedOffice
        } else {
            FileKind::LegacyOffice
        });
    }
    if looks_like_email(bytes) {
        return Some(FileKind::Eml);
    }
    csv_delimiter(bytes).map(|delimiter| FileKind::Csv { delimiter })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Intake and the upload list agree: every kind intake reads is an
    /// upload type, every upload type is a kind intake reads, and the kinds
    /// it refuses are none.
    #[test]
    fn intake_reads_exactly_the_upload_types() {
        let kinds = [
            FileKind::Pdf,
            FileKind::Image(ImageFormat::Png),
            FileKind::Image(ImageFormat::Jpeg),
            FileKind::Image(ImageFormat::Tiff),
            FileKind::Image(ImageFormat::WebP),
            FileKind::Image(ImageFormat::Gif),
            FileKind::Image(ImageFormat::Bmp),
            FileKind::Image(ImageFormat::Avif),
            FileKind::Docx,
            FileKind::Pptx,
            FileKind::Xlsx,
            FileKind::Zip,
            FileKind::Csv { delimiter: b',' },
            FileKind::Eml,
            FileKind::Msg,
            FileKind::EncryptedOffice,
            FileKind::LegacyOffice,
            FileKind::Heic,
        ];
        let mut read: Vec<&str> = kinds.iter().filter_map(|k| k.upload_kind()).collect();
        read.sort_unstable();
        let mut listed: Vec<&str> = ocr_core::file_types::UPLOAD_TYPES
            .iter()
            .map(|t| t.kind)
            .collect();
        listed.sort_unstable();
        assert_eq!(read, listed);
        for refused in [
            FileKind::EncryptedOffice,
            FileKind::LegacyOffice,
            FileKind::Heic,
        ] {
            assert_eq!(refused.upload_kind(), None);
        }
    }

    #[test]
    fn kinds_come_from_bytes() {
        assert_eq!(sniff(b"%PDF-1.7\n..."), Some(FileKind::Pdf));
        assert_eq!(sniff(b"MZ\x90\x00\x03\x00\x00\x00\x04\x00"), None);
        assert_eq!(sniff(b""), None);
        assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0\0\0"), Some(FileKind::Heic));
        assert_eq!(
            sniff(b"name;amount\nA;1\nB;2\n"),
            Some(FileKind::Csv { delimiter: b';' })
        );
        assert_eq!(
            sniff(b"a,\"b,c\",d\n1,\"2,3\",4\n"),
            Some(FileKind::Csv { delimiter: b',' })
        );
        assert_eq!(sniff(b"just some prose without any structure\n"), None);
        assert_eq!(
            sniff(b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Hi\r\n\r\nBody"),
            Some(FileKind::Eml)
        );
        let mut ole = OLE_MAGIC.to_vec();
        ole.extend([0u8; 100]);
        assert_eq!(sniff(&ole), Some(FileKind::LegacyOffice));
        ole.extend(
            "EncryptedPackage"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes()),
        );
        assert_eq!(sniff(&ole), Some(FileKind::EncryptedOffice));
        // An Outlook message, even one carrying an encrypted document.
        let mut attached = OLE_MAGIC.to_vec();
        attached.extend(
            "EncryptedPackage"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes()),
        );
        assert_eq!(
            sniff(&crate::msg::tests::sample_msg(&attached)),
            Some(FileKind::Msg)
        );
    }
}
