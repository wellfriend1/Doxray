//! ZIP reading with the decompression-bomb guards of architecture §5.2,
//! checked from the central directory before anything is extracted: total
//! uncompressed size and the per-entry compression ratio. Each read is
//! bounded by the declared size, so an archive that lies about its sizes is
//! rejected too. Used for ZIP uploads and for Office packages.

use std::io::{BufRead, BufReader, Cursor, Read};

use ocr_core::{OcrError, OcrErrorCode, OcrResult};

use crate::Limits;

/// Entries smaller than this are not ratio-checked: they cannot be bombs,
/// and tiny repetitive files compress well past 100:1.
const RATIO_FLOOR: u64 = 64 * 1024;

/// One file entry, described from the central directory.
#[derive(Clone, Debug)]
pub struct EntryInfo {
    pub index: usize,
    /// Display name, control characters removed.
    pub name: String,
    pub size: u64,
    /// `None` when the entry is unsafe: an absolute path, `..`, or a symlink.
    pub safe: bool,
    pub encrypted: bool,
}

pub struct SafeZip<'a> {
    archive: zip::ZipArchive<Cursor<&'a [u8]>>,
    pub entries: Vec<EntryInfo>,
}

fn rejected(detail: impl Into<String>) -> OcrError {
    OcrError::new(OcrErrorCode::ArchiveRejected, detail)
}

/// A name safe to show: control characters dropped, length capped.
pub fn display_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(255).collect()
}

impl<'a> SafeZip<'a> {
    /// Opens an archive and applies the bomb guards to every file entry.
    pub fn open(bytes: &'a [u8], limits: &Limits) -> OcrResult<SafeZip<'a>> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("zip: {e}")))?;
        let mut entries = Vec::new();
        let mut total = 0u64;
        for index in 0..archive.len() {
            let f = archive
                .by_index_raw(index)
                .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("zip: {e}")))?;
            if f.is_dir() {
                continue;
            }
            let (size, packed) = (f.size(), f.compressed_size());
            total = total.saturating_add(size);
            if total > limits.max_archive_bytes {
                return Err(rejected(format!(
                    "uncompressed total over {} bytes",
                    limits.max_archive_bytes
                )));
            }
            if size >= RATIO_FLOOR
                && size > packed.max(1).saturating_mul(limits.max_compression_ratio)
            {
                return Err(rejected(format!(
                    "entry {} expands {}:1",
                    display_name(&String::from_utf8_lossy(f.name_raw())),
                    size / packed.max(1)
                )));
            }
            // zip 9 refuses to decode a name that is not valid in its declared
            // encoding; such an entry is listed by its lossy name and is never safe.
            let decoded = f.name().ok().map(|n| n.into_owned());
            let safe = f.enclosed_name().is_some()
                && !f.is_symlink()
                && decoded
                    .as_deref()
                    .is_some_and(|n| !n.starts_with('/') && !n.contains('\\'));
            let shown =
                decoded.unwrap_or_else(|| String::from_utf8_lossy(f.name_raw()).into_owned());
            entries.push(EntryInfo {
                index,
                name: display_name(&shown),
                size,
                safe,
                encrypted: f.encrypted(),
            });
        }
        Ok(SafeZip { archive, entries })
    }

    /// Reads one entry, refusing more bytes than it declared.
    pub fn read(&mut self, entry: &EntryInfo) -> OcrResult<Vec<u8>> {
        let f = self.archive.by_index(entry.index).map_err(|e| match e {
            zip::result::ZipError::UnsupportedArchive(m) if m.contains("assword") => {
                OcrError::new(OcrErrorCode::FileEncrypted, "encrypted zip entry")
            }
            e => OcrError::new(OcrErrorCode::FileCorrupt, format!("zip: {e}")),
        })?;
        let mut out = Vec::with_capacity(entry.size.min(64 << 20) as usize);
        f.take(entry.size.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("zip: {e}")))?;
        if out.len() as u64 > entry.size {
            return Err(rejected(format!(
                "entry {} is larger than declared",
                entry.name
            )));
        }
        Ok(out)
    }

    /// Reads an entry by exact name.
    pub fn read_named(&mut self, name: &str) -> Option<Vec<u8>> {
        let e = self.entries.iter().find(|e| e.name == name)?.clone();
        self.read(&e).ok()
    }

    /// Reads an entry by name as UTF-8 text.
    pub fn read_text(&mut self, name: &str) -> Option<String> {
        self.read_named(name)
            .and_then(|b| String::from_utf8(b).ok())
    }

    /// Streams an entry by exact name, decompressing as it is read; a read
    /// past the size the entry declared fails (as [`SafeZip::read`]
    /// refuses it). Office parts are parsed from this without being held.
    pub fn reader(&mut self, name: &str) -> Option<impl BufRead + '_> {
        let e = self.entries.iter().find(|e| e.name == name)?.clone();
        let file = self.archive.by_index(e.index).ok()?;
        Some(BufReader::with_capacity(
            64 * 1024,
            Declared {
                inner: file,
                left: e.size,
            },
        ))
    }
}

/// A reader that fails once its source gives more bytes than declared.
struct Declared<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Declared<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // One byte more than is left is enough to see a lie.
        let want = buf
            .len()
            .min(self.left.saturating_add(1).min(usize::MAX as u64) as usize);
        let n = self.inner.read(&mut buf[..want])?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| std::io::Error::other("entry is larger than declared"))?;
        Ok(n)
    }
}
