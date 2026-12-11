//! File-backed, ordinal-preserving ZIP/ZIP64 discovery.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Write};

use rawzip::{CompressionMethod, FileReader, ReaderAt, ZipArchive, ZipEntry, ZipFileHeaderRecord};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::containers::{Child, Discovery, Payload};
use crate::contracts::{Finding, Locator, SourceEdge};

const MAX_INVENTORY: u64 = 100_000;
const MAX_METADATA_NAME: usize = 255;
pub(crate) const PASSWORD_REQUIRED: &str = "encrypted ZIP entry requires a scoped password";

#[derive(Serialize)]
pub(crate) struct Member {
    ordinal: u64,
    pub name: String,
    pub central_offset: u64,
    pub expanded: u64,
    compressed: u64,
    pub directory: bool,
    reason: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct Inventory {
    pub entries: u64,
    pub directories: u64,
    pub rejected: u64,
    pub members: Vec<Member>,
    pub next: Option<u64>,
}

#[derive(Clone, Default, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
pub struct AuditCensus {
    pub entries: u64,
    pub verified_payloads: u64,
    pub directories: u64,
    pub rejected: u64,
    pub verified_expanded_bytes: u64,
    pub charged_expanded_bytes: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub nested_entries: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub nested_verified_payloads: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub nested_rejected_entries: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub nested_directories: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub nested_charged_bytes: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub incomplete_nested_archives: u64,
}

fn zero(value: &u64) -> bool {
    *value == 0
}

impl AuditCensus {
    pub(crate) fn total_charge(&self) -> u64 {
        self.charged_expanded_bytes
            .saturating_add(self.nested_charged_bytes)
    }

    pub(crate) fn include_nested(&mut self, child: Self) {
        self.nested_entries += child.entries + child.nested_entries;
        self.nested_verified_payloads += child.verified_payloads + child.nested_verified_payloads;
        self.nested_rejected_entries += child.rejected + child.nested_rejected_entries;
        self.nested_directories += child.directories + child.nested_directories;
        self.nested_charged_bytes += child.total_charge();
        self.incomplete_nested_archives += child.incomplete_nested_archives;
    }
}

#[derive(Serialize)]
struct AuditRow {
    member: Member,
    status: &'static str,
    sha256: Option<String>,
    finding: Option<String>,
}

/// Visit and hash payloads without retaining decompressed members in memory.
/// The caller commits the manifest only after the directory closes cleanly.
pub(crate) fn audit(file: File, budget: u64, mut output: impl Write) -> io::Result<AuditCensus> {
    const MEMBER_LIMIT: u64 = 64 << 20;
    let mut census = AuditCensus::default();
    scan(file, MAX_INVENTORY, |member, method, local| {
        census.entries += 1;
        let mut row = AuditRow {
            member,
            status: "rejected",
            sha256: None,
            finding: None,
        };
        if let Some(reason) = row.member.reason {
            row.finding = Some(reason.into());
        } else if row.member.directory && row.member.expanded == 0 {
            row.status = "directory";
            census.directories += 1;
        } else if row.member.directory {
            row.finding = Some("directory entry declares a payload".into());
        } else if row.member.expanded > MEMBER_LIMIT
            || row.member.expanded > budget - census.charged_expanded_bytes
        {
            row.finding = Some("expanded byte allowance exhausted".into());
        } else {
            census.charged_expanded_bytes += row.member.expanded;
            let mut hasher = Sha256::new();
            match inflate_into(
                &local,
                method,
                row.member.expanded,
                row.member.compressed,
                &mut hasher,
            ) {
                Ok(()) => {
                    row.sha256 = Some(format!("{:x}", hasher.finalize()));
                    row.status = "payload_verified";
                    census.verified_payloads += 1;
                    census.verified_expanded_bytes += row.member.expanded;
                }
                Err(error) => row.finding = Some(error.to_string()),
            }
        }
        census.rejected += (row.status == "rejected") as u64;
        serde_json::to_writer(&mut output, &row).map_err(io::Error::other)?;
        output.write_all(b"\n")
    })?;
    output.flush()?;
    Ok(census)
}

pub(crate) fn inventory(file: File, after: u64, limit: usize) -> io::Result<Inventory> {
    if limit > 128 || after > MAX_INVENTORY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid ZIP inventory range",
        ));
    }
    let mut result = Inventory {
        entries: 0,
        directories: 0,
        rejected: 0,
        members: Vec::new(),
        next: None,
    };
    scan(file, MAX_INVENTORY, |entry, _, _| {
        result.entries += 1;
        result.directories += entry.directory as u64;
        result.rejected += entry.reason.is_some() as u64;
        if entry.ordinal > after && result.members.len() < limit {
            result.members.push(entry);
        }
        Ok(())
    })?;
    if result
        .members
        .last()
        .is_some_and(|entry| entry.ordinal < result.entries)
    {
        result.next = result.members.last().map(|entry| entry.ordinal);
    }
    Ok(result)
}

pub(crate) fn discover(file: File, max_children: u64, max_expand: u64) -> Discovery {
    discover_selected(file, max_children, max_expand, None, None)
}

pub(crate) fn has_office_manifest(file: File) -> bool {
    let mut manifest = None;
    let result = scan(file, 512, |member, method, local| {
        if member.name == "[Content_Types].xml" {
            if manifest.is_some()
                || member.reason.is_some()
                || member.expanded > 2 << 20
                || member.directory
            {
                return Err(io::Error::other("invalid Office content types member"));
            }
            manifest = Some(inflate(&local, method, member.expanded, member.compressed)?);
        }
        Ok(())
    });
    result.is_ok() && manifest.is_some_and(|bytes| crate::office::recognizes_manifest(&bytes))
}

pub(crate) fn selected(
    file: File,
    ordinals: &BTreeSet<u64>,
    max_expand: u64,
    password: Option<&[u8]>,
) -> Discovery {
    discover_selected(file, MAX_INVENTORY, max_expand, Some(ordinals), password)
}

/// Materialize one bounded member at a time for a cross-partition admission.
/// The returned census certifies a complete traversal, including rejections.
pub(crate) fn admit_all(
    file: File,
    budget: u64,
    inventory_limit: u64,
    after: u64,
    census: &mut AuditCensus,
    password: Option<&[u8]>,
    mut admit: impl FnMut(u64, &mut AuditCensus, Child) -> io::Result<()>,
) -> io::Result<()> {
    const MAX_MEMBER: u64 = 32 << 20;
    if census.entries != after || census.total_charge() > budget {
        return Err(io::Error::other("ZIP admission checkpoint is inconsistent"));
    }
    let decrypt_file = password.map(|_| file.try_clone()).transpose()?;
    let mut encrypted = None;
    scan(
        file,
        inventory_limit.min(MAX_INVENTORY),
        |entry, method, local| {
            if entry.ordinal <= after {
                return Ok(());
            }
            census.entries += 1;
            if entry.directory && entry.reason.is_none() && entry.expanded == 0 {
                census.directories += 1;
                return Ok(());
            }
            let mut child = Child {
                edge: SourceEdge::ZipMember {
                    ordinal: entry.ordinal as usize,
                    central_offset: Some(entry.central_offset),
                },
                name: entry.name.clone(),
                payload: None,
                finding: None,
            };
            let unlock = password.is_some() && entry.reason == Some(PASSWORD_REQUIRED);
            if let Some(reason) = entry.reason.filter(|_| !unlock) {
                child.finding = Some(finding("archive_member_rejected", reason));
            } else if entry.directory
                || entry.expanded > MAX_MEMBER
                || entry.expanded > budget - census.total_charge()
            {
                child.finding = Some(finding(
                    "archive_member_rejected",
                    "ZIP member exceeds its expansion allowance or is a directory with a payload",
                ));
            } else {
                census.charged_expanded_bytes += entry.expanded;
                let payload = match password.filter(|_| unlock) {
                    Some(password) => {
                        let file = decrypt_file.as_ref().expect("password supplied");
                        match open_password_zip(&mut encrypted, file) {
                            Ok(archive) => decrypt_member(archive, &entry, password),
                            Err(error) => Err(error),
                        }
                    }
                    None => inflate(&local, method, entry.expanded, entry.compressed),
                };
                match payload {
                    Ok(bytes) => {
                        child.payload = Some(Payload::Memory(bytes));
                        census.verified_payloads += 1;
                        census.verified_expanded_bytes += entry.expanded;
                    }
                    Err(error) if unlock => {
                        child.finding =
                            Some(finding("archive_member_unavailable", error.to_string()))
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::InvalidData
                                | io::ErrorKind::InvalidInput
                                | io::ErrorKind::UnexpectedEof
                        ) =>
                    {
                        child.finding =
                            Some(finding("archive_member_unavailable", error.to_string()))
                    }
                    Err(error) => return Err(error),
                }
            }
            if child.finding.is_some() {
                census.rejected += 1;
            }
            admit(entry.ordinal, census, child)
        },
    )
}

fn open_password_zip<'a>(
    opened: &'a mut Option<zip::ZipArchive<File>>,
    file: &File,
) -> io::Result<&'a mut zip::ZipArchive<File>> {
    if opened.is_none() {
        if file.metadata()?.len() > 64 << 20 {
            return Err(zip_invalid(
                "encrypted ZIP exceeds the password lane size limit",
            ));
        }
        let archive = zip::ZipArchive::new(file.try_clone()?).map_err(io::Error::other)?;
        if archive.len() > 4096 || archive.has_duplicate_names() {
            return Err(zip_invalid(
                "encrypted ZIP exceeds the index limit or has duplicate names",
            ));
        }
        *opened = Some(archive);
    }
    Ok(opened.as_mut().expect("encrypted ZIP was opened"))
}

pub(crate) fn validate_structure(file: File) -> io::Result<u64> {
    validate_nested_structure(file, MAX_INVENTORY)
}

pub(crate) fn validate_nested_structure(file: File, limit: u64) -> io::Result<u64> {
    let mut entries = 0;
    scan(file, limit.min(MAX_INVENTORY), |_, _, _| {
        entries += 1;
        Ok(())
    })?;
    Ok(entries)
}

fn discover_selected(
    file: File,
    inventory_limit: u64,
    max_expand: u64,
    selected: Option<&BTreeSet<u64>>,
    password: Option<&[u8]>,
) -> Discovery {
    let mut children = Vec::new();
    let mut charged = 0;
    let mut encrypted = None;
    let decrypt_file = password.and_then(|_| file.try_clone().ok());
    let result = scan(file, inventory_limit, |entry, method, local| {
        if let Some(selected) = selected {
            if !selected.contains(&entry.ordinal) {
                return Ok(());
            }
        } else if entry.directory && entry.reason.is_none() {
            return Ok(());
        }
        let mut child = Child {
            edge: SourceEdge::ZipMember {
                ordinal: entry.ordinal as usize,
                central_offset: Some(entry.central_offset),
            },
            name: entry.name.clone(),
            payload: None,
            finding: None,
        };
        let unlock = password.is_some() && entry.reason == Some(PASSWORD_REQUIRED);
        if let Some(reason) = entry.reason.filter(|_| !unlock) {
            child.finding = Some(finding("archive_member_rejected", reason));
        } else if entry.directory {
            child.finding = Some(finding(
                "archive_member_rejected",
                "selected slot is a directory, not a document",
            ));
        } else if entry.expanded > max_expand - charged {
            child.finding = Some(finding(
                "archive_member_rejected",
                "ZIP expanded byte budget exhausted",
            ));
        } else {
            charged += entry.expanded;
            let bytes = if let Some(password) = password.filter(|_| unlock) {
                let file = decrypt_file
                    .as_ref()
                    .ok_or_else(|| io::Error::other("encrypted ZIP handle is unavailable"))?;
                Some(decrypt_member(
                    open_password_zip(&mut encrypted, file)?,
                    &entry,
                    password,
                )?)
            } else {
                None
            };
            match bytes.map_or_else(
                || inflate(&local, method, entry.expanded, entry.compressed),
                Ok,
            ) {
                Ok(bytes) => child.payload = Some(Payload::Memory(bytes)),
                Err(error) => {
                    child.finding = Some(finding("archive_member_unavailable", error.to_string()))
                }
            }
        }
        children.push(child);
        Ok(())
    });
    if let Err(error) = result {
        return Discovery {
            children: Vec::new(),
            finding: Some(finding("archive_discovery_incomplete", error.to_string())),
        };
    }
    if selected.is_some_and(|ordinals| ordinals.len() != children.len()) {
        return Discovery {
            children: Vec::new(),
            finding: Some(finding(
                "archive_selection_incomplete",
                "at least one selected ordinal is absent",
            )),
        };
    }
    Discovery {
        children,
        finding: None,
    }
}

fn decrypt_member(
    archive: &mut zip::ZipArchive<File>,
    entry: &Member,
    password: &[u8],
) -> io::Result<Vec<u8>> {
    let member = archive
        .by_index_decrypt(entry.ordinal as usize - 1, password)
        .map_err(|_| io::Error::other("encrypted ZIP member could not be opened"))?;
    if member.central_header_start() != entry.central_offset
        || !member.encrypted()
        || member.size() != entry.expanded
        || member.compressed_size() != entry.compressed
        || !matches!(
            member.compression(),
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
        )
    {
        return Err(io::Error::other(
            "encrypted ZIP metadata or compression is outside the selected profile",
        ));
    }
    let mut bytes = Vec::new();
    member
        .take(entry.expanded + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| io::Error::other("encrypted ZIP member did not authenticate or decompress"))?;
    if bytes.len() as u64 != entry.expanded {
        return Err(io::Error::other(
            "encrypted ZIP member does not match its declared size",
        ));
    }
    Ok(bytes)
}

fn scan(
    file: File,
    limit: u64,
    mut visit: impl FnMut(Member, CompressionMethod, ZipEntry<'_, FileReader>) -> io::Result<()>,
) -> io::Result<()> {
    let length = file.metadata()?.len();
    let ranges = FileReader::from(file.try_clone()?);
    let mut buffer = vec![0; rawzip::RECOMMENDED_BUFFER_SIZE];
    let archive = ZipArchive::from_file(file, &mut buffer).map_err(zip_error)?;
    let expected = archive.entries_hint();
    let directory = archive.directory_offset();
    if expected > limit || directory > length {
        return Err(zip_invalid(
            "ZIP directory exceeds the selected inventory limits",
        ));
    }
    let mut headers = BTreeMap::<u64, u64>::new();
    let mut entries = archive.entries(&mut buffer);
    let mut local_buffer = vec![0; rawzip::RECOMMENDED_BUFFER_SIZE];
    let mut ordinal = 0;
    while let Some(entry) = entries.next_entry().map_err(zip_error)? {
        ordinal += 1;
        if ordinal > expected {
            return Err(zip_invalid(
                "ZIP entry count differs from its directory footer",
            ));
        }
        let local = archive.get_entry(entry.wayfinder()).map_err(zip_error)?;
        let header = local.local_header(&mut local_buffer).map_err(zip_error)?;
        let (start, end) = local.compressed_data_range();
        let base = entry.local_header_offset();
        if base >= start
            || end < start
            || end > directory
            || end - start != entry.compressed_size_hint()
        {
            return Err(zip_invalid("ZIP entry leaves its declared archive range"));
        }
        let owned_end = if entry.flags().has_data_descriptor() {
            descriptor_end(&ranges, &local, &entry, end, directory)?
        } else {
            end
        };
        if headers
            .range(..=base)
            .next_back()
            .is_some_and(|(_, previous_end)| *previous_end > base)
            || headers
                .range(base..)
                .next()
                .is_some_and(|(next, _)| *next < owned_end)
        {
            return Err(zip_invalid(
                "ZIP entry headers or compressed data overlap or leave the archive range",
            ));
        }
        headers.insert(base, owned_end);
        let path = entry.file_path();
        let central_name: &[u8] = path.as_ref();
        let local_path = header.file_path();
        let local_name: &[u8] = local_path.as_ref();
        let sizes_match = if entry.flags().has_data_descriptor() {
            (header.compressed_size_hint() == 0
                || header.compressed_size_hint() == entry.compressed_size_hint())
                && (header.uncompressed_size_hint() == 0
                    || header.uncompressed_size_hint() == entry.uncompressed_size_hint())
                && (header.crc32() == 0 || header.crc32() == entry.crc32())
        } else {
            header.compressed_size_hint() == entry.compressed_size_hint()
                && header.uncompressed_size_hint() == entry.uncompressed_size_hint()
                && header.crc32() == entry.crc32()
        };
        let reason = if central_name != local_name
            || entry.flags() != header.flags()
            || entry.compression_method() != header.compression_method()
            || !sizes_match
        {
            Some("ZIP local and central headers disagree")
        } else {
            unsupported(&entry, central_name)
        };
        let member = Member {
            ordinal,
            name: String::from_utf8_lossy(central_name)
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_METADATA_NAME)
                .collect(),
            central_offset: entry.central_directory_offset(),
            expanded: entry.uncompressed_size_hint(),
            compressed: entry.compressed_size_hint(),
            directory: entry.is_dir(),
            reason,
        };
        visit(member, entry.compression_method(), local)?;
    }
    if ordinal != expected {
        return Err(zip_invalid("ZIP inventory is incomplete"));
    }
    Ok(())
}

fn zip_invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn zip_error(error: rawzip::Error) -> io::Error {
    if matches!(error.kind(), rawzip::ErrorKind::IO(_)) {
        if let rawzip::ErrorKind::IO(error) = error.into_kind() {
            return error;
        }
        unreachable!("raw ZIP I/O error kind was checked");
    }
    io::Error::new(io::ErrorKind::InvalidData, error)
}

fn descriptor_end(
    file: &FileReader,
    local: &ZipEntry<'_, FileReader>,
    entry: &ZipFileHeaderRecord<'_>,
    end: u64,
    directory: u64,
) -> io::Result<u64> {
    let invalid = || zip_invalid("ZIP data descriptor does not match the directory");
    let descriptor = local
        .reader()
        .data_descriptor()
        .map_err(zip_error)?
        .ok_or_else(invalid)?;
    let compressed = entry.compressed_size_hint();
    let expanded = entry.uncompressed_size_hint();
    let crc = entry.crc32();
    if descriptor.crc32() != crc
        || descriptor.compressed_size() != compressed
        || descriptor.uncompressed_size() != expanded
    {
        return Err(invalid());
    }
    let mut raw = [0_u8; 24];
    let available = (directory - end).min(raw.len() as u64) as usize;
    file.read_exact_at(&mut raw[..available], end)?;
    let bytes = &raw[..available];
    let signature = b"PK\x07\x08";
    let start = if bytes.starts_with(signature) {
        signature.len()
    } else {
        0
    };
    let payload = &bytes[start..];
    let mut expected = Vec::from(crc.to_le_bytes());
    expected.extend(compressed.to_le_bytes());
    expected.extend(expanded.to_le_bytes());
    if payload.starts_with(&expected) {
        return Ok(end + (start + expected.len()) as u64);
    }
    if let (Ok(compressed), Ok(expanded)) = (u32::try_from(compressed), u32::try_from(expanded)) {
        expected.truncate(4);
        expected.extend(compressed.to_le_bytes());
        expected.extend(expanded.to_le_bytes());
        if payload.starts_with(&expected) {
            return Ok(end + (start + expected.len()) as u64);
        }
    }
    Err(invalid())
}

fn unsupported(entry: &ZipFileHeaderRecord<'_>, name: &[u8]) -> Option<&'static str> {
    let host_mode = entry.external_attributes() >> 16 & 0o170000;
    let safe_path = !name.is_empty()
        && !name.starts_with(b"/")
        && !name.iter().any(|&byte| matches!(byte, b'\\' | b':' | 0))
        && !name.split(|byte| *byte == b'/').any(|part| part == b"..");
    if !safe_path
        || !matches!(host_mode, 0 | 0o040000 | 0o100000)
        || (host_mode == 0o040000 && !entry.is_dir())
    {
        return Some("unsafe path or special ZIP entry");
    }
    let expanded = entry.uncompressed_size_hint();
    let compressed = entry.compressed_size_hint();
    if expanded >= 64 * 1024 && expanded > compressed.max(1).saturating_mul(100) {
        return Some("ZIP compression ratio exceeds the selected profile");
    }
    let flags = entry.flags();
    if flags.has_strong_encryption()
        || flags.is_masked()
        || (flags.is_encrypted() && entry.is_dir())
    {
        return Some("unsupported encrypted ZIP entry");
    }
    if flags.is_encrypted() {
        return Some(PASSWORD_REQUIRED);
    }
    if !matches!(
        entry.compression_method(),
        CompressionMethod::STORE | CompressionMethod::DEFLATE
    ) {
        return Some("ZIP compression method is outside the selected profile");
    }
    None
}

fn inflate(
    local: &ZipEntry<'_, FileReader>,
    method: CompressionMethod,
    size: u64,
    compressed: u64,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    inflate_into(local, method, size, compressed, &mut bytes)?;
    Ok(bytes)
}

fn inflate_into(
    local: &ZipEntry<'_, FileReader>,
    method: CompressionMethod,
    size: u64,
    compressed: u64,
    output: &mut impl Write,
) -> io::Result<()> {
    let count = if method == CompressionMethod::STORE {
        if size != compressed {
            return Err(zip_invalid("stored member sizes differ"));
        }
        io::copy(
            &mut local.verifying_reader(local.reader()).take(size + 1),
            output,
        )?
    } else {
        let mut decoder = flate2::read::DeflateDecoder::new(local.reader());
        let count = io::copy(
            &mut local.verifying_reader(&mut decoder).take(size + 1),
            output,
        )?;
        if decoder.total_in() != compressed {
            return Err(zip_invalid(
                "DEFLATE member does not consume its declared range",
            ));
        }
        count
    };
    if count != size {
        return Err(zip_invalid("ZIP expanded size differs from the directory"));
    }
    Ok(())
}

fn finding(code: &str, detail: impl Into<String>) -> Finding {
    Finding::new(code, detail).at(Locator::Source)
}
