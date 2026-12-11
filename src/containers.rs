//! Bounded child enumeration for the local workflow. Names are metadata only.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use ocr_intake::{eml, safezip::display_name};

use crate::contracts::{Finding, Locator, SourceEdge, SourceFormat};

const MAX_CHILDREN: usize = 48;
const MAX_BATCH_ROOT_CHILDREN: usize = 4096;
const MAX_EXPANDED: u64 = 32 << 20;
const MAX_MAIL_BYTES: u64 = 4 << 20;
const TAR_SCAN_BYTES: u64 = 40 << 20;
/// Decoded TAR/7z allowance when members are staged on disk rather than in
/// memory. The batch's own expanded-byte budget still bounds each job.
const MAX_SPOOLED_ARCHIVE_BYTES: u64 = 1 << 30;

pub(crate) struct Child {
    pub edge: SourceEdge,
    pub name: String,
    pub payload: Option<Payload>,
    pub finding: Option<Finding>,
}

pub(crate) enum Payload {
    Memory(Vec<u8>),
    Spool { file: Arc<Mutex<File>>, offset: u64, bytes: u64 },
}

impl Payload {
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(bytes) => bytes.len() as u64,
            Self::Spool { bytes, .. } => *bytes,
        }
    }

    fn spooled_end(&self) -> Option<u64> {
        match self {
            Self::Spool { offset, bytes, .. } => Some(offset.saturating_add(*bytes)),
            Self::Memory(_) => None,
        }
    }

    pub fn with_reader<T>(&self, read: impl FnOnce(&mut dyn Read) -> io::Result<T>) -> io::Result<T> {
        match self {
            Self::Memory(bytes) => read(&mut bytes.as_slice()),
            Self::Spool { file, offset, bytes } => {
                let mut file = file.lock().map_err(|_| io::Error::other("archive spool is unavailable"))?;
                file.seek(SeekFrom::Start(*offset))?;
                read(&mut Read::by_ref(&mut *file).take(*bytes))
            }
        }
    }
}

/// With a spool, stage verified members on disk until the entire decoder pass
/// succeeds. The anonymous file is released even if the admission process dies.
fn stage_payload(
    mut reader: impl Read,
    size: u64,
    spool: Option<&Arc<Mutex<File>>>,
) -> io::Result<Option<Payload>> {
    let Some(spool) = spool else {
        let mut bytes = Vec::new();
        return Ok((reader.take(size + 1).read_to_end(&mut bytes).is_ok()
            && bytes.len() as u64 == size)
            .then_some(Payload::Memory(bytes)));
    };
    let mut file = spool.lock().map_err(|_| io::Error::other("archive spool is unavailable"))?;
    let offset = file.seek(SeekFrom::End(0))?;
    let mut buffer = [0; 64 << 10];
    let mut remaining = size;
    while remaining > 0 {
        let amount = remaining.min(buffer.len() as u64) as usize;
        if reader.read_exact(&mut buffer[..amount]).is_err() {
            return Ok(None);
        }
        file.write_all(&buffer[..amount])?;
        remaining -= amount as u64;
    }
    if !matches!(io::copy(&mut reader.take(1), &mut io::sink()), Ok(0)) {
        return Ok(None);
    }
    Ok(Some(Payload::Spool { file: Arc::clone(spool), offset, bytes: size }))
}

#[derive(Default)]
pub(crate) struct Discovery {
    pub children: Vec<Child>,
    pub finding: Option<Finding>,
}

impl Discovery {
    pub(crate) fn restrict_to_pdf_attachments(&mut self) -> io::Result<()> {
        for child in &mut self.children {
            let Some(payload) = &child.payload else {
                continue;
            };
            let pdf = payload.with_reader(|reader| {
                let mut header = Vec::with_capacity(1024);
                reader.take(1024).read_to_end(&mut header)?;
                Ok(crate::is_pdf_header(&header))
            })?;
            if !pdf {
                child.payload = None;
                child.finding = Some(finding(
                    "mail_attachment_outside_policy",
                    "The authenticated delivery route admits PDF attachments only",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct NestedScan {
    pub discovery: Discovery,
    pub entries: u64,
    pub directories: u64,
    pub charged_bytes: u64,
    /// Largest byte offset reached in the shared spool; zero without one.
    pub spool_high_water: u64,
}

fn spool_high_water(discovery: &Discovery) -> u64 {
    discovery
        .children
        .iter()
        .filter_map(|child| child.payload.as_ref()?.spooled_end())
        .max()
        .unwrap_or(0)
}

pub(crate) fn supports_batch_inventory(format: SourceFormat) -> bool {
    matches!(
        format,
        SourceFormat::Zip
            | SourceFormat::Tar
            | SourceFormat::TarGz
            | SourceFormat::TarXz
            | SourceFormat::TarBz2
            | SourceFormat::SevenZip
    )
}

pub(crate) fn source_format(path: &Path, name: &str, is_pdf: bool) -> io::Result<SourceFormat> {
    let mut header = Vec::with_capacity(8_192);
    File::open(path)?.take(8_192).read_to_end(&mut header)?;
    let ext = Path::new(name).extension();
    let is = |kind: &str| ext.is_some_and(|ext| ext.eq_ignore_ascii_case(kind));
    if header.starts_with(b"PK\x03\x04") || header.starts_with(b"PK\x05\x06") {
        let office_name = ext.is_some_and(|ext| {
            ["docx", "xlsx", "pptx", "odt", "ods", "odp"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        });
        let file = File::open(path)?;
        let office = office_name
            || (file.metadata()?.len() <= crate::office::MAX_PACKAGE
                && crate::zipmeta::has_office_manifest(file));
        return Ok(if office {
            SourceFormat::Other
        } else {
            SourceFormat::Zip
        });
    }
    if is("eml") && ocr_core::file_types::looks_like_email(&header) {
        return Ok(SourceFormat::Eml);
    }
    if is("msg") && header.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
        return Ok(SourceFormat::Msg);
    }
    if is("mbox") && header.starts_with(b"From ") {
        return Ok(SourceFormat::Mbox);
    }
    if is("tar") && header.get(257..262).is_some_and(|magic| magic == b"ustar") {
        return Ok(SourceFormat::Tar);
    }
    if (is("tgz") || name.to_ascii_lowercase().ends_with(".tar.gz"))
        && header.starts_with(&[0x1f, 0x8b])
    {
        return Ok(SourceFormat::TarGz);
    }
    let lower = name.to_ascii_lowercase();
    if (is("txz") || lower.ends_with(".tar.xz")) && header.starts_with(b"\xfd7zXZ\x00") {
        return Ok(SourceFormat::TarXz);
    }
    if (is("tbz2") || is("tbz") || lower.ends_with(".tar.bz2")) && header.starts_with(b"BZh") {
        return Ok(SourceFormat::TarBz2);
    }
    if header.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return Ok(SourceFormat::SevenZip);
    }
    Ok(if is_pdf {
        SourceFormat::Pdf
    } else {
        SourceFormat::Other
    })
}

pub(crate) fn discover(
    format: SourceFormat,
    path: &Path,
    password: Option<&[u8]>,
) -> io::Result<Discovery> {
    match format {
        SourceFormat::Zip => Ok(crate::zipmeta::discover(
            File::open(path)?,
            MAX_CHILDREN as u64,
            MAX_EXPANDED,
        )),
        SourceFormat::Eml => mail_children(path),
        SourceFormat::Msg => msg_children(path),
        SourceFormat::Mbox => mbox_children(path),
        SourceFormat::Tar | SourceFormat::TarGz | SourceFormat::TarXz | SourceFormat::TarBz2 => {
            Ok(tar_scan(format, path, TAR_SCAN_BYTES + 1, MAX_CHILDREN, false, None)?.discovery)
        }
        SourceFormat::SevenZip => Ok(seven_zip(
            path,
            password,
            MAX_EXPANDED,
            MAX_CHILDREN,
            &mut NestedScan::default(),
            None,
        )?),
        SourceFormat::Other => office_parts(path),
        _ => Ok(Discovery::default()),
    }
}

/// Shared batch limits cover bytes the decoder visits, including skipped
/// TAR payloads and the work of decoding a solid 7z block.
pub(crate) fn discover_nested(
    format: SourceFormat,
    path: &Path,
    budget: u64,
    entry_limit: u64,
) -> io::Result<NestedScan> {
    discover_with_limit(format, path, budget, entry_limit.min(MAX_CHILDREN as u64), None)
}

/// The batch can place a larger top-level member inventory across its
/// partitions. The decoder and total expanded-byte limits still apply.
pub(crate) fn discover_batch_root(
    format: SourceFormat,
    path: &Path,
    budget: u64,
    entry_limit: u64,
    scratch: Option<&Path>,
) -> crate::store::Result<NestedScan> {
    let spool = scratch
        .map(|directory| {
            crate::resources::reserve_disk(directory, budget.min(MAX_SPOOLED_ARCHIVE_BYTES))?;
            Ok::<_, crate::RunError>(Arc::new(Mutex::new(tempfile::tempfile_in(directory)?)))
        })
        .transpose()?;
    Ok(discover_with_limit(
        format,
        path,
        budget,
        entry_limit.min(MAX_BATCH_ROOT_CHILDREN as u64),
        spool.as_ref(),
    )?)
}

fn discover_with_limit(
    format: SourceFormat,
    path: &Path,
    budget: u64,
    entry_limit: u64,
    spool: Option<&Arc<Mutex<File>>>,
) -> io::Result<NestedScan> {
    let entries = entry_limit as usize;
    match format {
        SourceFormat::Tar | SourceFormat::TarGz | SourceFormat::TarXz | SourceFormat::TarBz2 => {
            let wire = fs::metadata(path)?.len();
            // The scan budget includes headers and final padding. No extra
            // decoded-byte probe is allowed beyond the batch allowance.
            let scan_cap = if spool.is_some() { MAX_SPOOLED_ARCHIVE_BYTES } else { TAR_SCAN_BYTES };
            let limit = budget
                .min(scan_cap + 1)
                .min(wire.max(4096).saturating_mul(128));
            tar_scan(format, path, limit, entries, true, spool)
        }
        SourceFormat::SevenZip => {
            let mut scan = NestedScan::default();
            let cap = if spool.is_some() { MAX_SPOOLED_ARCHIVE_BYTES } else { MAX_EXPANDED };
            scan.discovery = seven_zip(path, None, budget.min(cap), entries, &mut scan, spool)?;
            scan.spool_high_water = spool_high_water(&scan.discovery);
            Ok(scan)
        }
        _ => Ok(NestedScan {
            discovery: incomplete(
                "nested_discovery_unqualified",
                "Nested representation is outside the batch archive discovery profile",
            )?,
            ..NestedScan::default()
        }),
    }
}

pub(crate) fn has_discovery(format: SourceFormat, path: &Path) -> io::Result<bool> {
    if format.is_container() {
        return Ok(true);
    }
    if format != SourceFormat::Other {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut prefix = [0; 4];
    Ok(file.read(&mut prefix)? == prefix.len() && prefix == *b"PK\x03\x04")
}

fn office_parts(path: &Path) -> io::Result<Discovery> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() > crate::office::MAX_PACKAGE {
        return Ok(Discovery::default());
    }
    let mut signature = [0_u8; 4];
    if file.read(&mut signature)? != signature.len() || signature != *b"PK\x03\x04" {
        return Ok(Discovery::default());
    }
    use std::io::Seek;
    file.rewind()?;
    let ooxml = crate::zipmeta::has_office_manifest(file.try_clone()?);
    file.rewind()?;
    let mut archive = match zip::ZipArchive::new(file) {
        Ok(archive) => archive,
        _ => {
            return incomplete(
                "office_embedded_inventory_unavailable",
                "Office package member inventory is damaged or exceeds its limit",
            );
        }
    };
    if archive.len() > 512
        || archive.has_duplicate_names()
        || !archive
            .has_overlapping_entries()
            .is_ok_and(|overlap| !overlap)
    {
        return incomplete(
            "office_embedded_inventory_unavailable",
            "Office package member inventory is damaged or exceeds its limit",
        );
    }
    if !ooxml {
        let mut media_type = String::new();
        let odf = archive.by_name("mimetype").ok().is_some_and(|entry| {
            !entry.encrypted()
                && entry.take(128).read_to_string(&mut media_type).is_ok()
                && matches!(
                    media_type.as_str(),
                    "application/vnd.oasis.opendocument.text"
                        | "application/vnd.oasis.opendocument.spreadsheet"
                        | "application/vnd.oasis.opendocument.presentation"
                )
        });
        if !odf {
            return Ok(Discovery::default());
        }
    }
    let mut discovery = Discovery::default();
    let mut remaining = MAX_EXPANDED;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(io::Error::other)?;
        let part = entry.name().map_err(io::Error::other)?.into_owned();
        let (directory, name) = part.rsplit_once('/').unwrap_or(("", part.as_str()));
        if !matches!(
            directory,
            "word/media"
                | "word/embeddings"
                | "xl/media"
                | "xl/embeddings"
                | "ppt/media"
                | "ppt/embeddings"
                | "Pictures"
        ) || entry.is_dir()
        {
            continue;
        }
        if discovery.children.len() == MAX_CHILDREN {
            discovery.finding = Some(finding(
                "office_embedded_inventory_limit",
                "Office package exceeds the embedded member count",
            ));
            break;
        }
        let size = entry.size();
        let readable = size <= remaining
            && size <= 8 << 20
            && size <= entry.compressed_size().max(4096).saturating_mul(128)
            && !entry.encrypted()
            && matches!(entry.unix_mode().unwrap_or(0) & 0o170000, 0 | 0o100000)
            && safe_member_name(entry.name_raw());
        drop(entry);
        let mut bytes = Vec::new();
        let mut reason = None;
        if readable {
            remaining -= size;
            let decoded = archive.by_index(index).ok().is_some_and(|member| {
                member.take(size + 1).read_to_end(&mut bytes).is_ok() && bytes.len() as u64 == size
            });
            if !decoded {
                reason = Some("Office embedded member failed its length or decompression check");
            }
        } else {
            reason = Some("Office embedded member is unsafe, encrypted or outside its byte budget");
        }
        if reason.is_none() && !known_embedded(name, &bytes) {
            reason = Some(
                "Office embedded representation is outside the supported native reader profile",
            );
        }
        discovery.children.push(Child {
            edge: SourceEdge::OfficePart {
                ordinal: index + 1,
                part: part.clone(),
            },
            name: display_name(name),
            payload: reason.is_none().then_some(Payload::Memory(bytes)),
            finding: reason.map(|reason| finding("office_embedded_member_unavailable", reason)),
        });
    }
    Ok(discovery)
}

fn known_embedded(name: &str, bytes: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        Path::new(&name).extension().and_then(|ext| ext.to_str()),
        Some(
            "png"
                | "jpeg"
                | "jpg"
                | "tif"
                | "tiff"
                | "webp"
                | "bmp"
                | "gif"
                | "pdf"
                | "docx"
                | "xlsx"
                | "pptx"
        )
    ) && (ocr_intake::sniff(bytes).is_some()
        || bytes.starts_with(b"%PDF-")
        || bytes.starts_with(b"PK\x03\x04"))
}

fn seven_zip(
    path: &Path,
    password: Option<&[u8]>,
    expanded_limit: u64,
    entry_limit: usize,
    scan: &mut NestedScan,
    spool: Option<&Arc<Mutex<File>>>,
) -> io::Result<Discovery> {
    use sevenz_rust2::{ArchiveReader, EntryDecision, Password};
    let password = match password.map(std::str::from_utf8).transpose() {
        Ok(password) => password.map_or_else(Password::empty, Password::from),
        Err(_) => return incomplete("archive_password_invalid", "7z passwords must be UTF-8"),
    };
    let file = File::open(path)?;
    let source_limit = if spool.is_some() { MAX_SPOOLED_ARCHIVE_BYTES } else { MAX_EXPANDED };
    if file.metadata()?.len() > source_limit {
        return incomplete(
            "archive_size_limit",
            "7z source exceeds its compressed byte limit",
        );
    }
    let mut archive = match ArchiveReader::new_with_memory_limit(file, password, 32 << 10) {
        Ok(archive) => archive,
        Err(_) => {
            return incomplete(
                "archive_unreadable",
                "7z header is unsupported, damaged or requires a scoped password",
            );
        }
    };
    archive.set_thread_count(1);
    let members = &archive.archive().files;
    let member_count = members.len();
    let payload = members
        .iter()
        .fold(0_u64, |total, entry| total.saturating_add(entry.size()));
    let blocks = archive.archive().blocks.iter().fold(0_u64, |total, block| {
        total.saturating_add(block.get_unpack_size())
    });
    let expanded = payload.max(blocks);
    if member_count > entry_limit || expanded > expanded_limit {
        return incomplete(
            "archive_expansion_limit",
            "7z member count or expanded size exceeds the discovery profile",
        );
    }
    scan.charged_bytes = expanded;
    let mut discovery = Discovery::default();
    let mut ordinal = 0;
    let mut remaining = expanded_limit;
    let mut staging_error = None;
    let result = archive.for_each_entries_with_decision(|entry, stream| {
        ordinal += 1;
        if ordinal > entry_limit || entry.size() > remaining {
            discovery.finding = Some(finding(
                "archive_expansion_limit",
                "7z expansion exceeded its declared bounds",
            ));
            return Ok(EntryDecision::Stop);
        }
        scan.entries += 1;
        remaining -= entry.size();
        if entry.is_directory() && !entry.is_anti_item() {
            scan.directories += 1;
            return Ok(EntryDecision::Continue);
        }
        let windows_link = entry.windows_attributes() & 0x400 != 0;
        let unix_type = (entry.windows_attributes() >> 16) & 0o170000;
        let payload = match stage_payload(stream, entry.size(), spool) {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                discovery.finding = Some(finding(
                    "archive_member_unavailable",
                    "7z member did not decode to its declared size",
                ));
                return Ok(EntryDecision::Stop);
            }
            Err(error) => {
                staging_error = Some(error);
                return Ok(EntryDecision::Stop);
            }
        };
        let admissible = !entry.is_anti_item()
            && !windows_link
            && matches!(unix_type, 0 | 0o100000)
            && safe_member_name(entry.name().as_bytes())
            && entry.size() <= crate::store::MAX_SOURCE_BYTES;
        discovery.children.push(Child {
            edge: SourceEdge::SevenZipMember { ordinal },
            name: display_name(entry.name()),
            payload: admissible.then_some(payload),
            finding: (!admissible).then(|| {
                finding(
                    "archive_member_rejected",
                    if entry.size() > crate::store::MAX_SOURCE_BYTES {
                        "7z member exceeds its source byte limit"
                    } else {
                        "7z link, unsafe name or special entry is not a document"
                    },
                )
            }),
        });
        Ok(EntryDecision::Continue)
    });
    if let Some(error) = staging_error {
        return Err(error);
    }
    if result.is_err() || ordinal != member_count {
        return incomplete(
            "archive_unreadable",
            "7z member integrity, compression or scoped password check failed",
        );
    }
    if discovery.finding.is_some() {
        discovery.children.clear();
    }
    Ok(discovery)
}

fn finding(code: &str, detail: impl Into<String>) -> Finding {
    Finding::new(code, detail).at(Locator::Source)
}

fn safe_member_name(name: &[u8]) -> bool {
    !name.is_empty()
        && !name.starts_with(b"/")
        && !name.iter().any(|&byte| matches!(byte, b'\\' | b':' | 0))
        && !name.split(|&byte| byte == b'/').any(|part| part == b"..")
}

fn incomplete(code: &str, detail: impl Into<String>) -> io::Result<Discovery> {
    Ok(Discovery {
        finding: Some(finding(code, detail)),
        children: Vec::new(),
    })
}

fn mail_children(path: &Path) -> io::Result<Discovery> {
    if fs::metadata(path)?.len() > MAX_MAIL_BYTES {
        return incomplete("mail_size_limit", "Message exceeds the v1 discovery limit");
    }
    let part = eml::parse_part(&fs::read(path)?, 0);
    let mut result = Discovery {
        finding: Some(finding(
            "mail_discovery_unqualified",
            "The native workflow considers named or explicit attachments; mail coverage is not certified",
        )),
        ..Discovery::default()
    };
    let mut remaining = MAX_CHILDREN;
    if !visit_mime(part, &mut Vec::new(), &mut remaining, &mut result.children) {
        return incomplete(
            "container_entry_limit",
            "Too many parts for v1 MIME enumeration",
        );
    }
    Ok(result)
}

fn msg_children(path: &Path) -> io::Result<Discovery> {
    if fs::metadata(path)?.len() > MAX_MAIL_BYTES {
        return incomplete("mail_size_limit", "MSG exceeds the v1 discovery limit");
    }
    let bytes = fs::read(path)?;
    if !ocr_intake::msg::is_msg(&bytes) {
        return incomplete(
            "msg_format_unavailable",
            "The compound file is not a supported MSG",
        );
    }
    let mail = match ocr_intake::msg::read_message(&bytes) {
        Ok(mail) => mail,
        Err(error) => return incomplete("msg_read_failed", error.to_string()),
    };
    let mut result = Discovery {
        finding: Some(finding(
            "msg_discovery_unqualified",
            "Legacy OLE submessage storage and mail provenance require review",
        )),
        ..Discovery::default()
    };
    let mut expanded = 0;
    for (index, attachment) in mail.attachments.into_iter().enumerate() {
        if index >= MAX_CHILDREN || expanded + attachment.bytes.len() as u64 > MAX_EXPANDED {
            return incomplete(
                "mail_expansion_limit",
                "MSG attachment inventory exceeds the local limits",
            );
        }
        expanded += attachment.bytes.len() as u64;
        result.children.push(Child {
            edge: SourceEdge::MsgAttachment { ordinal: index + 1 },
            name: display_name(&attachment.name),
            payload: Some(Payload::Memory(attachment.bytes)),
            finding: None,
        });
    }
    Ok(result)
}

fn mbox_children(path: &Path) -> io::Result<Discovery> {
    if fs::metadata(path)?.len() > MAX_MAIL_BYTES {
        return incomplete("mail_size_limit", "MBOX exceeds the v1 discovery limit");
    }
    let bytes = fs::read(path)?;
    let mut marks = Vec::new();
    let mut offset = 0;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b"From ") {
            // mboxrd uses an envelope delimiter and consistently quoting
            // body lines. Ambiguous unescaped lines stop discovery.
            let text = std::str::from_utf8(line).unwrap_or_default();
            let items: Vec<_> = text.split_ascii_whitespace().collect();
            if items.len() < 7
                || !["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].contains(&items[2])
            {
                return incomplete(
                    "mbox_ambiguous_delimiter",
                    "Invalid or unescaped MBOX delimiter",
                );
            }
            marks.push((offset, offset + line.len()));
            if marks.len() > MAX_CHILDREN {
                return incomplete(
                    "container_entry_limit",
                    "Too many messages for bounded MBOX discovery",
                );
            }
        }
        offset += line.len();
    }
    let mut result = Discovery {
        finding: Some(finding(
            "mbox_discovery_unqualified",
            "Detected mboxrd framing; original envelope and sender are unverified",
        )),
        ..Discovery::default()
    };
    for (index, &(start, body)) in marks.iter().enumerate() {
        let end = marks.get(index + 1).map_or(bytes.len(), |entry| entry.0);
        let message = &bytes[body..end];
        let valid = ocr_core::file_types::looks_like_email(message);
        let mut decoded = Vec::with_capacity(message.len());
        if valid {
            for line in message.split_inclusive(|&byte| byte == b'\n') {
                let prefix = line.iter().take_while(|&&byte| byte == b'>').count();
                if prefix > 0 && line[prefix..].starts_with(b"From ") {
                    decoded.extend_from_slice(&line[1..]);
                } else {
                    decoded.extend_from_slice(line);
                }
            }
        }
        result.children.push(Child {
            edge: SourceEdge::MailMessage {
                ordinal: index + 1,
                start: start as u64,
                end: end as u64,
            },
            name: format!("message-{}.eml", index + 1),
            payload: valid.then_some(Payload::Memory(decoded)),
            finding: (!valid)
                .then(|| finding("mbox_message_unreadable", "Message headers did not resolve")),
        });
    }
    Ok(result)
}

fn tar_scan(
    format: SourceFormat,
    path: &Path,
    limit: u64,
    entry_limit: usize,
    strict: bool,
    spool: Option<&Arc<Mutex<File>>>,
) -> io::Result<NestedScan> {
    let file = File::open(path)?;
    let uncompressed_bytes = (format == SourceFormat::Tar).then_some(file.metadata()?.len());
    let decoder: Box<dyn Read> = match format {
        SourceFormat::Tar => Box::new(file),
        SourceFormat::TarGz => Box::new(flate2::read::MultiGzDecoder::new(file)),
        SourceFormat::TarXz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, 32 << 10)),
        SourceFormat::TarBz2 => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a TAR format",
            ));
        }
    };
    let mut reader = decoder.take(limit);
    let mut scan = NestedScan::default();
    scan.discovery = tar_children(&mut reader, limit, entry_limit, strict, &mut scan, spool)?;
    scan.spool_high_water = spool_high_water(&scan.discovery);
    scan.charged_bytes = limit - reader.limit();
    if reader.limit() == 0 && uncompressed_bytes != Some(limit) {
        scan.discovery = incomplete(
            "tar_expansion_limit",
            "TAR exceeds its decoded scan allowance",
        )?;
    }
    Ok(scan)
}

fn tar_children(
    reader: &mut impl Read,
    limit: u64,
    entry_limit: usize,
    strict: bool,
    scan: &mut NestedScan,
    spool: Option<&Arc<Mutex<File>>>,
) -> io::Result<Discovery> {
    let mut archive = tar::Archive::new(reader);
    let entries = match archive.entries() {
        Ok(entries) => entries.raw(true),
        Err(error) => return incomplete("tar_read_failed", error.to_string()),
    };
    let mut result = Discovery::default();
    let mut expanded = 0;
    let (scan_cap, payload_cap) = if spool.is_some() {
        (MAX_SPOOLED_ARCHIVE_BYTES, MAX_SPOOLED_ARCHIVE_BYTES)
    } else {
        (TAR_SCAN_BYTES, MAX_EXPANDED)
    };
    for (index, item) in entries.enumerate() {
        let mut entry = match item {
            Ok(entry) => entry,
            Err(error) => return incomplete("tar_read_failed", error.to_string()),
        };
        if index >= entry_limit {
            return incomplete(
                "container_entry_limit",
                "Too many TAR entries for local discovery",
            );
        }
        scan.entries += 1;
        let offset = entry.raw_header_position();
        if entry
            .raw_file_position()
            .checked_add(entry.size())
            .is_none_or(|end| end > limit.min(scan_cap))
        {
            return incomplete(
                "tar_expansion_limit",
                "TAR declared range exceeds the decoded scan budget",
            );
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() && (!strict || entry.size() == 0) {
            scan.directories += 1;
            continue;
        }
        let name = entry.path_bytes();
        let safe = safe_member_name(&name);
        let mut child = Child {
            edge: SourceEdge::TarMember {
                ordinal: index + 1,
                decompressed_offset: offset,
            },
            name: display_name(&String::from_utf8_lossy(&name)),
            payload: None,
            finding: None,
        };
        if kind.is_file()
            && safe
            && entry.size() <= (payload_cap - expanded).min(crate::store::MAX_SOURCE_BYTES)
        {
            let size = entry.size();
            expanded += size;
            child.payload = stage_payload(&mut entry, size, spool)?;
            if child.payload.is_none() {
                return incomplete("tar_member_unavailable", "Truncated TAR member");
            }
        } else {
            child.finding = Some(finding(
                "tar_member_rejected",
                "Special, unsafe, or over-limit TAR member",
            ));
            if !kind.is_file() {
                result.finding = Some(finding(
                    "tar_extensions_unqualified",
                    "TAR link or extended metadata was not applied",
                ));
            }
        }
        result.children.push(child);
    }
    let mut decoder = archive.into_inner();
    if strict {
        let mut zeros = [0; 8192];
        let mut padding = 0;
        loop {
            match decoder.read(&mut zeros) {
                Ok(0) => break,
                Ok(count) if zeros[..count].iter().all(|&byte| byte == 0) => padding += count,
                Ok(_) => {
                    return incomplete(
                        "tar_trailing_data",
                        "TAR contains data after its terminator",
                    );
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return incomplete("tar_read_failed", error.to_string()),
            }
        }
        if padding < 512 {
            return incomplete(
                "tar_missing_terminator",
                "TAR did not end in two zero blocks",
            );
        }
    } else if let Err(error) = io::copy(&mut decoder, &mut io::sink()) {
        return incomplete("tar_read_failed", error.to_string());
    }
    Ok(result)
}

fn visit_mime(
    part: eml::Part,
    path: &mut Vec<usize>,
    remaining: &mut usize,
    children: &mut Vec<Child>,
) -> bool {
    if *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    if !part.children.is_empty() {
        for (index, child) in part.children.into_iter().enumerate() {
            path.push(index + 1);
            let complete = visit_mime(child, path, remaining, children);
            path.pop();
            if !complete {
                return false;
            }
        }
    } else if part.filename.is_some() || part.disposition.as_deref() == Some("attachment") {
        let transfer = part
            .header("Content-Transfer-Encoding")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let supported = matches!(
            transfer.as_str(),
            "" | "7bit" | "8bit" | "binary" | "base64" | "quoted-printable"
        ) && !part.body.is_empty()
            && !part.content_type.starts_with("multipart/");
        children.push(Child {
            edge: SourceEdge::MimePart { path: path.clone() },
            name: part
                .filename
                .as_deref()
                .map(display_name)
                .unwrap_or_else(|| "attachment".into()),
            payload: supported.then_some(Payload::Memory(part.body)),
            finding: (!supported).then(|| {
                finding(
                    "mail_part_unavailable",
                    "Empty or unsupported MIME attachment",
                )
            }),
        });
    }
    true
}
